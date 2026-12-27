//! Audio event body, waveform preview, trim edge, gain strip and fade rendering.

use super::super::*;
use super::{
    EVENT_BORDER_WIDTH, EVENT_GAIN_INNER_INSET, EVENT_GAIN_MIN_WIDTH, EVENT_GAIN_STRIP_HEIGHT,
    EVENT_RULER_HEIGHT, EVENT_TOP, EVENT_TRIM_BOTTOM, RenderFrame, prepared_waveform_position,
};
use crate::editor::{
    clip_automation::Span,
    clip_boundary, clip_header_loop, clip_name,
    tracks::{clip_waveform_body, narrow_clips},
    trim::{self, loop_handles},
    waveform, waveform_frame,
    waveform_geometry::{WaveformMapping, WaveformWindow},
    waveform_musical_event,
};
use crate::theme;
use gpui::{Context, Div, Stateful, div, prelude::*, px, relative, rgb};
use hex_widgets::RangeSelectionZones;
use std::{rc::Rc, sync::Arc};

pub(super) fn add_event_elements(
    mut body: Stateful<Div>,
    view: &EditorView,
    frame: &RenderFrame<'_>,
    window: &gpui::Window,
    cx: &mut Context<EditorView>,
) -> Option<Stateful<Div>> {
    let active_theme = theme::ActiveTheme::get(cx);
    let source = frame.state.waveforms.get(&frame.clip.asset());
    // Structural edits retain their existing prepared/placement previews. The
    // amplitude path consumes this pane's same resolved events and receipt.
    let prepared = frame.state.audio_clip_waveforms.get(&frame.clip_id);
    let prepared_root = prepared.and_then(|view| prepared_event_root_waveform(frame.clip, view));
    let event_source = prepared.and_then(|view| view.event_source.as_ref());
    let live_amplitude =
        frame.placement.is_none() && frame.operation.is_none_or(is_event_amplitude_edit);
    let original = if source.is_some_and(|w| w.bounded_samples(0..1, 1).is_some()) {
        WaveformFidelity::Exact
    } else {
        WaveformFidelity::Coarse
    };
    let prepared_source = match prepared_root {
        None => PreparedSource::Absent,
        Some(waveform) => PreparedSource::Present {
            exact: waveform.bounded_exact_peaks_for_frames(0, 1, 1).is_some(),
            has_event_source: event_source.is_some(),
        },
    };
    let bounds_content = content_bounds(frame.root);
    let verified_file = frame
        .state
        .canonical_audio_source
        .as_ref()
        .and_then(|sources| sources.sources().get(&frame.clip.asset()))
        .and_then(|binding| match binding {
            hex_session::AudioSourceBinding::VerifiedFile(file) => Some(file),
            _ => None,
        });
    let frame_detail = if prepared.is_none()
        && let Some(waveform) = source.filter(|w| w.bounded_samples(0..1, 1).is_none())
        && let Some(file) = verified_file
        && let Some((src_start, src_end)) = super::super::projection::visible_event_source_span(
            &frame.state.project,
            frame.clip,
            super::super::projection::EventSpanView {
                root: frame.root,
                events: frame.preview,
                root_window: frame.root_window,
                first: frame.first,
                bounds_content,
            },
            waveform,
        ) {
        view.timeline_caches
            .waveform_detail_cache
            .borrow()
            .lookup_covering(file.waveform_detail_identity(), src_start, src_end)
    } else {
        None
    };
    let frame_source = if should_project_frame_source(FrameSourceProjection {
        preview: if frame.placement.is_some() {
            PreviewEdit::Placement
        } else {
            PreviewEdit::Operation(frame.operation)
        },
        has_audio_edit: frame.clip.audio_edit().is_some(),
        single_source: frame.events.sources.is_empty(),
        has_retained_roots: frame.clip.has_retained_audio_roots(),
        original,
        prepared: prepared_source,
    }) {
        waveform_frame::Projection::for_display_with_detail(
            &frame.state.project,
            frame.clip,
            waveform_frame::DisplaySources {
                original: source,
                detail: frame_detail
                    .as_ref()
                    .map(|(window_start, waveform)| (*window_start, waveform)),
                prepared,
            },
            waveform_frame::DisplayOverrides {
                fade: None,
                events: Some(std::borrow::Cow::Borrowed(frame.preview)),
                gain: frame.gain_preview,
            },
        )
    } else {
        None
    };
    let musical_source =
        if live_amplitude && event_source.is_some_and(|source| source.musical_clock.is_some()) {
            waveform_musical_event::Projection::for_display(
                &frame.state.project,
                frame.clip,
                prepared,
                None,
                frame.gain_preview,
                None,
            )
        } else {
            None
        };
    let grouped = frame.root.domain.grouped_gain_frames();
    let mut spans = Vec::new();
    if view.audio_detail.automation.is_some()
        && let Some(length) = grouped
        && let Some(span) = Span::source(frame.root_window, length)
    {
        spans.push(span);
    }
    let mut header_height = 0.;
    let scale = window.scale_factor();
    let stroke = 1.0 / scale.max(1.0);
    let mut bars = narrow_clips::Bars::default();
    let identity = frame.state.project.track(frame.track)?.color();
    let parent_active = view.displayed_clip_active(frame.clip_id, frame.clip.active());
    let parent_flavor = view.displayed_clip_flavor(frame.clip_id, frame.clip.flavor());
    let owner = frame.owner;
    let revision = frame.revision;
    for (index, event) in frame.preview.events.iter().enumerate() {
        let raw_a = event.start.max(bounds_content.0);
        let raw_b = event.end.min(bounds_content.1);
        if raw_a >= raw_b {
            continue;
        }
        let start = frame.frame_at(raw_a)?;
        let end = frame.frame_at(raw_b)?;
        let Some((visible_start, visible_end)) = frame.root_window.intersect(start, end) else {
            continue;
        };
        let event_id = event.id;
        let event_active = parent_active && event.active;
        let selected = view.audio_detail.event.contains_event(event.id);
        let width_fraction =
            (visible_end - visible_start) as f32 / frame.local.length.max(1) as f32;
        let event_pixel_width = width_fraction * frame.width;
        let left = frame.frame_to_x(visible_start);
        let retained = frame
            .preview
            .retained_source(event.source)
            .map(|source| &source.clip);
        let clip = retained.unwrap_or(frame.clip);
        let flavor = retained.map_or(parent_flavor, |clip| clip.flavor());
        let colors =
            clip_boundary::audio_colors(active_theme, identity, flavor, event_active, selected);
        let narrow = narrow_clips::is_narrow(event_pixel_width, scale);
        let border = !narrow && hex_widgets::rectangle_border_width(event_pixel_width) > 0.;
        let mut element = div()
            .id(("audio-event", event.id))
            .debug_selector(move || format!("audio-event-{}", event_id))
            .absolute()
            .inset_0()
            .overflow_hidden()
            .border_t_1()
            .border_b_1()
            .border_l(px(if border { stroke } else { 0. }))
            .border_color(gpui::transparent_black())
            .cursor(gpui::CursorStyle::Arrow)
            .on_mouse_down(
                gpui::MouseButton::Right,
                cx.listener(move |view, mouse: &gpui::MouseDownEvent, window, cx| {
                    if view.audio_detail.event.owner != Some(owner)
                        || view.audio_detail.event.revision != revision
                        || !view.event_context_current()
                        || view.audio_detail.event.gesture.is_some()
                        || view.edit_pending()
                    {
                        return;
                    }
                    let x = f32::from(mouse.position.x);
                    let hit = view
                        .event_context()
                        .and_then(|(_, root, _)| view.event_hit_position(&root, x));
                    let position = view.event_pointer_position(x, mouse.modifiers.secondary());
                    view.advance_audio_event_selection_intent();
                    view.audio_detail.focus.focus(window);
                    let selection = &mut view.audio_detail.event;
                    if !selection
                        .range
                        .is_some_and(|(a, b)| hit.is_some_and(|at| (a..b).contains(&at)))
                    {
                        selection.focus_event(event_id);
                        if let Some(position) = position {
                            selection.cursor = position;
                        }
                    }
                    selection.retained_selection = None;
                    selection.retained_ancestors.clear();
                    view.open_audio_event_menu(mouse.position, event_id, window, cx);
                    cx.stop_propagation();
                }),
            )
            .on_mouse_move(
                cx.listener(move |view, event: &gpui::MouseMoveEvent, _, cx| {
                    if event.pressed_button.is_some() {
                        return;
                    }
                    let editor = &mut view.audio_detail.event;
                    let content = editor.bounds.is_some_and(|bounds| {
                        event.position.y > bounds.top() + px(EVENT_TOP + EVENT_TRIM_BOTTOM)
                    });
                    if editor.set_fade_hover(owner, revision, event_id, content) {
                        cx.notify();
                    }
                }),
            )
            .on_hover(cx.listener(move |view, hovered: &bool, _, cx| {
                if !*hovered
                    && view
                        .audio_detail
                        .event
                        .set_fade_hover(owner, revision, event_id, false)
                {
                    cx.notify();
                }
            }));
        let handle_height = view
            .audio_detail
            .event
            .bounds
            .and_then(|bounds| {
                RangeSelectionZones::new(f32::from(bounds.size.height) - EVENT_RULER_HEIGHT, 0.0)
            })
            .map_or(0.0, |zones| (zones.handle_height() - 3.0).max(0.0));
        if view.audio_detail.automation.is_some() {
            header_height = handle_height;
            if grouped.is_none() {
                let _ = automation_spans(frame, *event, visible_start, visible_end, &mut spans);
            }
        }
        let show_left =
            event.start >= bounds_content.0 && i128::from(start) >= frame.root_window.start;
        let show_right = event.end <= bounds_content.1
            && frame
                .root_window
                .end()
                .is_some_and(|last| i128::from(end) <= last);
        // Keep the side strips below the header free for time selection.
        let trim = trim::handle_width(event_pixel_width);
        let inset = px(trim);
        if narrow {
            bars.push(
                f64::from(left)..f64::from(left + width_fraction),
                colors.fill,
                selected,
            );
            body = body.child(
                element
                    .top(px(EVENT_TOP))
                    .bottom(px(3.))
                    .left(relative(left))
                    .w(relative(width_fraction))
                    .cursor(if view.interaction.option_held {
                        gpui::CursorStyle::DragCopy
                    } else {
                        gpui::CursorStyle::OpenHand
                    }),
            );
            continue;
        }
        element = element.child(
            div()
                .absolute()
                .top_0()
                .left(if show_left { inset } else { px(0.) })
                .right(if show_right { inset } else { px(0.) })
                .h(px(handle_height))
                .cursor(if view.interaction.option_held {
                    gpui::CursorStyle::DragCopy
                } else {
                    gpui::CursorStyle::OpenHand
                }),
        );
        let wave = |surface: Div| {
            clip_waveform_body(div().child(waveform::clip_waveform_activity(surface, event_active)))
        };
        if let Some(pasted) = view
            .audio_detail
            .event
            .pending
            .as_ref()
            .filter(|p| p.owner == owner)
            .and_then(|p| p.waveform.as_ref())
            .filter(|p| event.start >= p.start && event.end <= p.end)
            .or_else(|| frame.placement?.transformed_waveform(*event))
        {
            element = element.child(wave(
                waveform::waveform_source_segment_gain_view_cached(
                    Arc::clone(&pasted.waveform),
                    0,
                    visible_start.saturating_sub(pasted.frame_start)
                        ..visible_end.saturating_sub(pasted.frame_start),
                    frame.clip_gain,
                    true,
                    Rc::clone(&view.audio_detail.waveform_geometry_cache),
                    colors.waveform_ink,
                )
                .debug_selector(move || format!("audio-event-waveform-{event_id}")),
            ));
        } else if let Some(placement) = frame.placement {
            if let Some(waveform) = placement.waveform(
                *event,
                visible_start,
                visible_end,
                Rc::clone(&view.audio_detail.waveform_geometry_cache),
                verified_file.map(|file| {
                    (
                        file.waveform_detail_identity(),
                        &view.timeline_caches.waveform_detail_cache,
                    )
                }),
                colors.waveform_ink,
            ) {
                element = element.child(wave(waveform));
            }
        } else if let Some(original) =
            super::original_waveform_event(&frame.events.events, index, *event)
        {
            let source_raw = prepared_waveform_position(*event, *original, raw_a)?;
            let source_root = frame.frame_at(source_raw)?;
            let source_frame = frame
                .clip
                .start()
                .checked_add(source_root.saturating_sub(frame.first))?
                .checked_add(visible_start - start)?;
            let end_frame = source_frame.checked_add(visible_end - visible_start)?;
            let fallback = if let Some(waveform) = prepared_root {
                // The prepared peaks include canonical event gain. Scale only
                // the held or pending difference on this fallback path.
                let gain = if event.gain == original.gain {
                    frame.clip_gain
                } else {
                    frame.clip_gain * (event.gain.linear() / original.gain.linear())
                };
                Some(WaveformWindow {
                    waveform: Arc::clone(waveform),
                    mapping: WaveformMapping::GainedSource {
                        timeline_origin: 0,
                        gain,
                        detail: true,
                    },
                    visible: source_root.checked_add(visible_start - start)?
                        ..source_root.checked_add(visible_end - start)?,
                })
            } else if prepared.is_none() {
                source
                    .filter(|_| frame.events.sources.is_empty())
                    .map(|waveform| {
                        let gain = Some(frame.clip_gain * event.gain.linear());
                        if frame.clip.audio_edit().is_none()
                            && waveform.bounded_samples(0..1, 1).is_none()
                            && let Some(file) = verified_file
                            && let Some((src_start, src_end)) =
                                crate::editor::waveform_source::visible_clip_source_span(
                                    frame.clip,
                                    frame.clip.start(),
                                    source_frame..end_frame,
                                    waveform.source_frames(),
                                )
                            && let Some((window_start, detail_waveform)) = view
                                .timeline_caches
                                .waveform_detail_cache
                                .borrow()
                                .lookup_covering(
                                    file.waveform_detail_identity(),
                                    src_start,
                                    src_end,
                                )
                        {
                            return WaveformWindow {
                                waveform: detail_waveform,
                                mapping: WaveformMapping::ClipDetail {
                                    clip: frame.clip.clone(),
                                    timeline_origin: frame.clip.start(),
                                    gain,
                                    fade: None,
                                    window_start,
                                    total_source_frames: waveform.source_frames(),
                                },
                                visible: source_frame..end_frame,
                            };
                        }
                        WaveformWindow {
                            waveform: Arc::clone(waveform),
                            mapping: WaveformMapping::Clip {
                                clip: frame.clip.clone(),
                                timeline_origin: frame.clip.start(),
                                gain,
                                fade: None,
                                fade_bounds: None,
                            },
                            visible: source_frame..end_frame,
                        }
                    })
            } else {
                None
            };
            let frame_window = frame_source
                .as_ref()
                .filter(|_| event.active)
                .and_then(|source| {
                    let visible =
                        waveform_frame::event_source_window(*event, visible_start..visible_end)?;
                    Some((source, visible))
                });
            let musical_window = musical_source.as_ref().filter(|_| event.active);
            let displayed = if let Some(((waveform, projection), visible)) = frame_window {
                Some(WaveformWindow {
                    waveform: Arc::clone(waveform),
                    mapping: WaveformMapping::Frame {
                        projection: Arc::clone(projection),
                        clock: waveform_frame::Clock::Event(event.id),
                        fallback: fallback.map(Arc::new),
                    },
                    visible,
                })
            } else if let Some((waveform, projection)) = musical_window {
                Some(WaveformWindow {
                    waveform: Arc::clone(waveform),
                    mapping: WaveformMapping::MusicalEventFade {
                        projection: Arc::clone(projection),
                        clock: waveform_musical_event::Clock::Event(*event),
                        fallback: fallback.map(Arc::new),
                    },
                    visible: visible_start..visible_end,
                })
            } else {
                fallback
            };
            if let Some(displayed) = displayed {
                let transient_fade = view.audio_detail.event.gesture.as_ref().is_some_and(
                    |g| matches!(g.kind, Kind::Fade(fade) if fade.event.id == event.id),
                );
                let body = waveform::timeline_waveform_view_cached_transient(
                    displayed.waveform,
                    displayed.mapping,
                    displayed.visible,
                    Rc::clone(&view.audio_detail.waveform_geometry_cache),
                    None,
                    colors.waveform_ink,
                    transient_fade,
                );
                let waveform =
                    body.debug_selector(move || format!("audio-event-waveform-{event_id}"));
                element = element.child(wave(waveform));
            }
        }
        let tempo = frame.state.project.tempo_map();
        let mut gradient = None;
        if loop_handles::audio_repeats(clip) {
            let at = if retained.is_some() {
                frame
                    .root
                    .event_source_frame_at(event.source, event.source_start, tempo)
                    .ok()
                    .and_then(|offset| {
                        offset
                            .checked_add(visible_start.saturating_sub(frame.frame_at(event.start)?))
                    })
            } else {
                Some(visible_start.saturating_sub(frame.first))
            };
            if let Some(a) = at.and_then(|offset| clip.start().checked_add(offset))
                && let Some(b) = a.checked_add(visible_end - visible_start)
            {
                gradient = clip_header_loop::audio(clip, tempo, a..b, event_pixel_width * scale);
                element = element.child(
                    loop_handles::audio_markers(clip, &frame.state.project, a, b, active_theme)
                        .opacity(theme::clip_detail_opacity(event_active)),
                );
            }
        }
        if !clip_name::notched_label_is_clipped(event_pixel_width, window.rem_size().into(), scale)
        {
            element = element.child(
                clip_name::passive_name_header(
                    active_theme,
                    clip.name(),
                    colors.header_fill,
                    event_active,
                    true,
                )
                .debug_selector(move || {
                    format!(
                        "audio-event-{}-{}",
                        event_id,
                        if event_active { "active" } else { "inactive" }
                    )
                }),
            );
        }
        let trim_corner = || {
            div()
                .absolute()
                .top_0()
                .h(px(EVENT_TRIM_BOTTOM - EVENT_BORDER_WIDTH))
                .w(inset)
        };
        if show_left {
            element = element.child(
                trim_corner()
                    .left_0()
                    .cursor(gpui::CursorStyle::ResizeLeftBracket),
            );
        }
        if show_right {
            element = element.child(
                trim_corner()
                    .right_0()
                    .cursor(gpui::CursorStyle::ResizeRightBracket),
            );
        }
        let retained_gain = view
            .audio_detail
            .event
            .retained_selection
            .as_ref()
            .filter(|(path, _)| {
                view.audio_detail.event.selected == Some(event_id)
                    && path.first() == Some(&event.source)
            })
            .and_then(|(path, id)| {
                frame
                    .preview
                    .sources
                    .iter()
                    .find(|source| Some(&source.id) == path.first())
                    .and_then(|source| retained_events(&source.clip, &path[1..]))
                    .and_then(|events| events.events.into_iter().find(|inner| inner.id == *id))
            })
            .map(|inner| inner.gain);
        let display_gain = retained_gain.unwrap_or(event.gain);
        let showing_gain_value = matches!(frame.operation, Some(AudioEventEdit::SetGain { event: id, .. }) if *id == event_id)
            || (matches!(frame.operation, Some(AudioEventEdit::SetGains { .. }))
                && view.audio_detail.event.contains_event(event_id))
            || (retained_gain.is_some()
                && matches!(
                    frame.operation,
                    Some(AudioEventEdit::SetRetainedGain { .. })
                ));
        if showing_gain_value {
            element = element.child(
                div()
                    .debug_selector(move || format!("audio-event-gain-value-{event_id}"))
                    .absolute()
                    .top(px(5.0))
                    .right(px(7.0))
                    .text_xs()
                    .bg(rgb(active_theme.color(theme::PaletteRole::Surface)))
                    .child(theme::text(format!(
                        "{:+.1} db",
                        f64::from(display_gain.millidb()) / 1000.0
                    ))),
            );
        }
        if event_pixel_width >= EVENT_GAIN_MIN_WIDTH
            && !view.audio_detail.event.fade_key_held
            && !view.interaction.time_selection_key_held
        {
            let gain = display_gain.millidb();
            element = element.child(
                div()
                    .id(("audio-event-gain", event_id))
                    .debug_selector(move || format!("audio-event-gain-{event_id}"))
                    .absolute()
                    .top_0()
                    .left(px(EVENT_GAIN_INNER_INSET))
                    .right(px(EVENT_GAIN_INNER_INSET))
                    .h(px(EVENT_GAIN_STRIP_HEIGHT))
                    .when(view.interaction.option_held, |style| {
                        style
                            .cursor(gpui::CursorStyle::ResizeUpDown)
                            .hover(move |style| {
                                style.bg(rgb(active_theme.color(theme::PaletteRole::Secondary)))
                            })
                    })
                    .when(!showing_gain_value, |style| {
                        style.tooltip(move |_, cx| {
                            cx.new(|_| waveform::ClipTooltip {
                                kind: crate::tooltips::Kind::control("event gain"),
                                name: format!(
                                    shortcut!(
                                        "gain {:+.1} db · ",
                                        option,
                                        "-drag vertically · shift for fine"
                                    ),
                                    f64::from(gain) / 1000.0
                                ),
                            })
                            .into()
                        })
                    }),
            );
        }
        element = element.children(view.event_fade_elements(
            frame.root,
            *event,
            start..end,
            visible_start..visible_end,
            frame.local.length,
            cx,
        ));
        body = body.child(
            clip_boundary::backdrop_shell(
                element,
                left,
                width_fraction,
                clip_boundary::Backdrop {
                    body: colors.fill,
                    header: colors.header_fill,
                    outline: colors.color,
                    hover_outline: colors.hover,
                    stroke,
                    header_height: clip_name::CLIP_NAME_HEIGHT,
                    header_gradient: gradient,
                    notch: clip_boundary::Notch::new(show_right && border),
                },
                true,
                move || format!("audio-event-trailing-{event_id}"),
            )
            .top(px(EVENT_TOP))
            .bottom(px(3.)),
        );
    }
    if let Some(layer) = bars.view(frame.track) {
        body = body.child(layer.top(px(EVENT_TOP)).bottom(px(3.)));
    }
    if !spans.is_empty()
        && let Some(graph) = view.automation_graph(spans, cx)
    {
        body = body.child(graph.top(px(EVENT_TOP + header_height)).bottom(px(3.)));
    }
    Some(body)
}

/// Translate visible event boundaries back to media frames. Split at warp
/// markers and source wraps so neither pointer edits nor strokes cross a seam.
fn automation_spans(
    frame: &RenderFrame<'_>,
    event: AudioEvent,
    start: u64,
    end: u64,
    spans: &mut Vec<Span>,
) -> Option<()> {
    let root = frame.root;
    let domain = &root.domain;
    let tempo = frame.state.project.tempo_map();
    let source = |frame| {
        let position = root
            .root_position_at(frame, tempo)
            .ok()?
            .clamp(event.start, event.end);
        event.source_start.checked_add(position - event.start)
    };
    let mut pos = source(start)?;
    let limit = source(end)?;
    let mut left = frame.frame_to_x(start);

    let length = domain.source_length;
    if length == 0 {
        return None;
    }
    let warp = root.event_warp_markers(event.source);
    let phase = if warp.is_some() {
        domain.warp_phase_beat().ok()?
    } else {
        domain.source_phase
    };
    // Bound repeated projections to display resolution for very short loops.
    let budget = (frame.width.ceil() as usize)
        .max(1)
        .saturating_add(warp.map_or(0, <[_]>::len));
    for _ in 0..budget {
        if pos >= limit {
            break;
        }
        let (offset, next, next_offset) = if let Some(markers) = warp {
            let period = markers.last()?.beat.raw();
            let beat = pos.checked_add(phase)?.checked_rem(period)?;
            let index = markers.partition_point(|m| m.beat.raw() <= beat);
            let a = markers.get(index.checked_sub(1)?)?;
            let b = markers.get(index)?;
            let next = limit.min(pos.saturating_add(b.beat.raw() - beat));
            let read = |at| {
                let delta = u128::from(at - a.beat.raw())
                    * u128::from(b.source_frame - a.source_frame)
                    / u128::from(b.beat.raw() - a.beat.raw());
                a.source_frame
                    .checked_sub(domain.source_offset)?
                    .checked_add(u64::try_from(delta).ok()?)
            };
            (read(beat)?, next, read(beat + (next - pos))?)
        } else {
            let read = |p| {
                root.event_source_frame_at(event.source, p, tempo)
                    .ok()?
                    .checked_add(phase)
            };
            let first = read(pos)?;
            let offset = if domain.looping {
                first % length
            } else {
                first
            };
            let remaining = read(limit)?.checked_sub(first)?;
            let count = remaining.min(length.checked_sub(offset)?);
            let next = if count == remaining {
                limit
            } else {
                root.event_source_position_at(
                    event.source,
                    first.checked_add(count)?.checked_sub(phase)?,
                    tempo,
                )
                .ok()?
            };
            (offset, next, offset + count)
        };
        if next <= pos {
            break;
        }
        let right_frame = if next == limit {
            end
        } else {
            frame.frame_at(
                event
                    .start
                    .checked_add(next.checked_sub(event.source_start)?)?,
            )?
        };
        let right = frame.frame_to_x(right_frame);
        if left < right && offset < next_offset {
            spans.push(Span {
                left,
                right,
                first: domain.source_offset.checked_add(offset)?,
                end: domain.source_offset.checked_add(next_offset)?,
            });
        }
        left = right;
        pos = next;
    }
    Some(())
}

#[derive(Clone, Copy)]
enum WaveformFidelity {
    Coarse,
    Exact,
}

#[derive(Clone, Copy)]
enum PreparedSource {
    Absent,
    Present { exact: bool, has_event_source: bool },
}

#[derive(Clone, Copy)]
enum PreviewEdit<'a> {
    Placement,
    Operation(Option<&'a AudioEventEdit>),
}

#[derive(Clone, Copy)]
struct FrameSourceProjection<'a> {
    preview: PreviewEdit<'a>,
    has_audio_edit: bool,
    single_source: bool,
    has_retained_roots: bool,
    original: WaveformFidelity,
    prepared: PreparedSource,
}

fn should_project_frame_source(input: FrameSourceProjection<'_>) -> bool {
    let PreviewEdit::Operation(operation) = input.preview else {
        return false;
    };
    // Streamed uniform-gain/mute clips have `audio_edit().is_some()` and
    // `prepared == None`; their fallback `WaveformMapping::Clip` returns empty
    // ranges. Project non-placement pending edits (such as Delete) directly
    // through `waveform_frame` so surviving events stay visible until commit.
    if matches!(input.prepared, PreparedSource::Absent)
        && input.has_audio_edit
        && input.single_source
    {
        return true;
    }
    let live_amplitude = operation.is_none_or(is_event_amplitude_edit);
    if !live_amplitude {
        return false;
    }
    // Once exact derived PCM is prepared for a peak-only file-backed clip, keep
    // canonical and non-fade-edit views on exact PCM instead of snapping to
    // coarse peak-only file bins.
    let prefer_prepared_pcm = matches!(input.original, WaveformFidelity::Coarse)
        && matches!(
            input.prepared,
            PreparedSource::Present {
                exact: true,
                has_event_source: false,
            }
        )
        && !input.has_retained_roots
        && !matches!(operation, Some(AudioEventEdit::SetFade { .. }));
    !prefer_prepared_pcm
}

#[cfg(all(test, not(feature = "ui-test-support")))]
mod tests {
    use super::*;

    #[test]
    fn event_waveform_projection_avoids_blank_pending_delete_and_coarse_downgrade() {
        let delete = AudioEventEdit::Delete { start: 10, end: 20 };
        let gain = AudioEventEdit::SetGain {
            event: 1,
            gain: hex_project::ClipGain::UNITY,
        };
        let fade = AudioEventEdit::SetFade {
            event: 1,
            fade: None,
        };
        let base = FrameSourceProjection {
            preview: PreviewEdit::Operation(None),
            has_audio_edit: true,
            single_source: true,
            has_retained_roots: false,
            original: WaveformFidelity::Coarse,
            prepared: PreparedSource::Present {
                exact: true,
                has_event_source: false,
            },
        };

        // Active placement previews never project through `waveform_frame`.
        assert!(!should_project_frame_source(FrameSourceProjection {
            preview: PreviewEdit::Placement,
            prepared: PreparedSource::Absent,
            ..base
        }));

        // Streamed uniform-gain clip (`has_audio_edit = true`, `prepared = Absent`):
        // pending Delete must project through `waveform_frame` rather than falling
        // into the empty `WaveformMapping::Clip` path.
        assert!(should_project_frame_source(FrameSourceProjection {
            preview: PreviewEdit::Operation(Some(&delete)),
            prepared: PreparedSource::Absent,
            ..base
        }));

        // Once exact derived PCM is prepared for a peak-only source, canonical,
        // pending Delete, and SetGain views keep exact prepared PCM while
        // SetFade still projects over the original unfaded peaks.
        assert!(!should_project_frame_source(base));
        assert!(!should_project_frame_source(FrameSourceProjection {
            preview: PreviewEdit::Operation(Some(&delete)),
            ..base
        }));
        assert!(!should_project_frame_source(FrameSourceProjection {
            preview: PreviewEdit::Operation(Some(&gain)),
            ..base
        }));
        assert!(should_project_frame_source(FrameSourceProjection {
            preview: PreviewEdit::Operation(Some(&fade)),
            ..base
        }));

        // Resident exact-PCM original preserves frame projection for canonical/amplitude.
        assert!(should_project_frame_source(FrameSourceProjection {
            original: WaveformFidelity::Exact,
            ..base
        }));
    }

    #[test]
    fn prepared_event_root_waveform_selects_preview_root_across_timing_modes() {
        use hex_project::{
            AudioViewResizeOperation, Command, Created, Editor, Project, Tempo, WarpMode,
            default_audio_warp,
        };
        use hex_session::{
            CachedPeak, CachedWaveform,
            service::{AudioClipWaveform, AudioPreviewWaveform},
        };

        let make_wf = |amp: f32| {
            Arc::new(
                CachedWaveform::from_peaks(
                    64,
                    vec![
                        [CachedPeak {
                            min: -amp,
                            max: amp
                        }; 2];
                        64
                    ],
                )
                .unwrap(),
            )
        };
        let outer = make_wf(0.2);
        let root_wf = make_wf(0.8);
        let with_root = AudioClipWaveform {
            waveform: Arc::clone(&outer),
            offset: 0,
            length: 64,
            preview_root: Some(AudioPreviewWaveform {
                waveform: Arc::clone(&root_wf),
                origin: 0,
            }),
            neutral_musical: None,
            event_source: None,
            event_sources: None,
        };
        let without_root = AudioClipWaveform {
            preview_root: None,
            ..with_root.clone()
        };

        for mode in ["frames", "musical", "frozen"] {
            let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
            let Created::Imported { clip, .. } = editor
                .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
                    name: mode.into(),
                    path: format!("{mode}.wav").into(),
                    sample_rate: 48_000,
                    frames: 4_096,
                }))
                .unwrap()
            else {
                panic!("import audio clip");
            };
            if mode == "musical" {
                let settings = default_audio_warp(
                    editor.project().clip(clip).unwrap(),
                    editor.project().tempo_map(),
                    WarpMode::RePitch,
                )
                .unwrap();
                editor
                    .execute(Command::from(hex_project::ClipCommand::SetAudioClipWarp {
                        clip,
                        settings: Some(settings),
                    }))
                    .unwrap();
            }
            if mode == "frozen" {
                editor
                    .execute(Command::from(
                        hex_project::ClipCommand::SetAudioClipMusical {
                            clip,
                            enabled: true,
                        },
                    ))
                    .unwrap();
                editor
                    .execute(Command::from(hex_project::TrackCommand::SetProjectTempo {
                        tempo: Tempo::new(90_000_000).unwrap(),
                    }))
                    .unwrap();
            }

            // Before PlayStart placement, prepared.waveform is the forward root.
            let unplaced = editor.project().clip(clip).unwrap();
            assert!(Arc::ptr_eq(
                prepared_event_root_waveform(unplaced, &without_root)
                    .expect("unplaced clip uses prepared.waveform"),
                &outer
            ));

            // After moving PlayStart, prepared.waveform is shifted to outer
            // Arrangement coordinates; event rendering must use preview_root
            // for Frames, Musical, and Frozen clips alike, and never fall back
            // to the shifted outer waveform when preview_root is absent.
            let root = unplaced.audio_event_root();
            let position = root.view_start + (root.view_end - root.view_start) / 2;
            editor
                .execute(Command::from(
                    hex_project::ClipCommand::ResizeAudioClipView {
                        clip,
                        operation: AudioViewResizeOperation::PlayStart { position },
                    },
                ))
                .unwrap();
            let placed = editor.project().clip(clip).unwrap();
            assert!(
                Arc::ptr_eq(
                    prepared_event_root_waveform(placed, &with_root)
                        .expect("placed clip must resolve preview_root"),
                    &root_wf
                ),
                "mode={mode} must select unshifted preview_root instead of outer waveform"
            );
            assert!(
                prepared_event_root_waveform(placed, &without_root).is_none(),
                "mode={mode} must not fall back to shifted outer waveform when preview_root is absent"
            );
        }
    }
}
