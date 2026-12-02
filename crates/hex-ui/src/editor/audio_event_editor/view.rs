use super::super::{
    waveform, waveform_frame,
    waveform_geometry::{WaveformMapping, WaveformWindow},
    waveform_musical_event,
};
use super::*;
use crate::diagnostics::ActionTraceContext as _;
use crate::theme;
use gpui::{Context, Div, MouseButton, canvas, div, prelude::*, px, relative, rgb};
use hex_widgets::{RANGE_HANDLE_FRACTION, RangeSelectionTarget, RangeSelectionZones};
use std::{rc::Rc, sync::Arc};

const EVENT_RULER_HEIGHT: f32 = super::super::timeline_strip::RULER_HEIGHT;
const EVENT_TOP: f32 = EVENT_RULER_HEIGHT + 1.0;

pub(in crate::editor) fn view(
    view: &mut EditorView,
    render_window: &gpui::Window,
    cx: &mut Context<EditorView>,
    ink: u32,
) -> Option<gpui::Stateful<Div>> {
    let (clip_id, root, _) = view.event_context()?;
    view.sync_audio_navigation();
    let analysis_source = view.state.as_ref().and_then(|state| {
        let clip = state.project.clip(clip_id)?;
        transients::supports_root(&root)
            .then(|| state.waveforms.get(&clip.asset()).cloned())
            .flatten()
    });
    view.sync_audio_event_transients(analysis_source, cx);
    let owner = (clip_id, view.project_generation);
    let state = view.state.as_ref()?;
    let revision = state.revision;
    let clip = state.project.clip(clip_id)?.clone();
    let gain_preview = view.waveform_clip_gain(&clip);
    let clip_gain = gain_preview.unwrap_or(clip.gain()).linear();
    let events = match clip.editable_audio_events() {
        Ok(events) => events,
        Err(error) => {
            return Some(
                div()
                    .id("audio-event-editor-limit")
                    .flex_1()
                    .text_xs()
                    .child(theme::text(error.0)),
            );
        }
    };
    if view.audio_detail.event.selected.is_some_and(|id| {
        !events.events.iter().any(|e| {
            e.id == id && e.start >= content_bounds(&root).0 && e.end <= content_bounds(&root).1
        })
    }) {
        view.audio_detail.event.selected = None;
        view.audio_detail.event.retained_selection = None;
    }
    let pending = view
        .audio_detail
        .event
        .pending
        .as_ref()
        .filter(|p| p.owner == owner);
    let operation = pending.map(|p| &p.operation).or_else(|| {
        view.audio_detail
            .event
            .gesture
            .as_ref()
            .and_then(|g| g.operation.as_ref())
    });
    let placement = pending.and_then(|p| p.placement.as_ref()).or_else(|| {
        view.audio_detail
            .event
            .gesture
            .as_ref()
            .and_then(|g| g.placement.as_ref())
    });
    let edited = pending.map(|p| p.preview.clone()).or_else(|| {
        placement.map(|p| p.clip().audio_events()).or_else(|| {
            operation.and_then(|op| events.edited(op.clone(), root.domain.clock.length()).ok())
        })
    });
    let intersections = edited
        .as_ref()
        .and(operation)
        .map(|op| {
            placement.map_or_else(
                || paint::replacement_spans(&events, op),
                |p| p.replacement_spans(&events, op),
            )
        })
        .unwrap_or_default();
    let preview = edited.unwrap_or_else(|| events.clone());
    let canonical_root = root;
    let root = placement.map_or_else(|| canonical_root.clone(), |p| p.clip().audio_event_root());
    let display_position = |position| placement.map_or(Some(position), |p| p.position(position));
    let local = view.event_frame_window(&canonical_root);
    let root_window = view
        .event_root_window(&canonical_root)?
        .shifted(placement.map_or(0, |p| p.frame_shift()))?;
    let project_window = view.display_event_project_window(&canonical_root)?;
    let viewport = project_window
        .visible_unsigned()
        .unwrap_or(Viewport::fit(0));
    let first = root
        .root_frame_at(editor_bounds(&root).0, state.project.tempo_map())
        .ok()?;
    let frame_at = |position: u64| root.root_frame_at(position, state.project.tempo_map()).ok();
    let frame_to_x = |frame: u64| root_window.fraction(i128::from(frame)).unwrap_or(0.0) as f32;
    let width = view
        .audio_detail
        .event
        .bounds
        .map_or(640.0, |bounds| f32::from(bounds.size.width));
    let mut body = div()
        .id("audio-events-waveform")
        .on_mouse_down(
            MouseButton::Middle,
            cx.listener(|view, event: &gpui::MouseDownEvent, window, cx| {
                if view.begin_audio_pan(false, event.position, window, cx) {
                    cx.stop_propagation();
                    cx.notify();
                }
            }),
        )
        .on_scroll_wheel(cx.listener(|view, event, window, cx| {
            if view.audio_navigation_wheel(event, false, window, cx) {
                cx.stop_propagation();
                cx.notify();
            }
        }))
        .debug_selector(|| "audio-events-waveform".into())
        .relative()
        .flex_1()
        .min_h_0()
        .w_full()
        .overflow_hidden()
        .bg(rgb(theme::color(theme::PaletteRole::Raised)))
        .cursor(gpui::CursorStyle::Arrow);
    let grid = super::super::musical_time::grid_lines(
        &state.project,
        viewport,
        width * (viewport.length as f64 / project_window.length.max(1) as f64) as f32,
        view.audio_detail.event.grid,
    );
    let negative_grid = super::super::musical_time::signed::negative_grid_lines(
        &state.project,
        project_window,
        width,
        view.audio_detail.event.grid,
    );
    for line in &grid {
        let x = project_window.fraction(i128::from(line.frame))? as f32;
        body = body.child(
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .left(relative(x))
                .w(px(1.0))
                .bg(rgb(theme::color(theme::PaletteRole::Grid))),
        );
    }
    for line in &negative_grid {
        let x = project_window.fraction(line.frame)? as f32;
        body = body.child(
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .left(relative(x))
                .w(px(if line.bar_start { 1.5 } else { 1.0 }))
                .bg(rgb(theme::color(theme::PaletteRole::Grid))),
        );
    }
    let mut ruler = super::super::timeline_strip::ruler_surface()
        .debug_selector(|| "audio-events-time-ruler".into())
        .absolute()
        .top_0()
        .left_0()
        .right_0();
    for tick in super::super::musical_time::ruler_ticks(
        &state.project,
        viewport,
        width * (viewport.length as f64 / project_window.length.max(1) as f64) as f32,
    ) {
        let x = project_window.fraction(i128::from(tick.frame))? as f32;
        ruler = ruler.children(super::super::timeline_strip::ruler_tick(
            x,
            tick.label,
            tick.bar_start,
            tick.meter_marker,
            tick.fragmentary_bar,
        ));
    }
    for tick in super::super::musical_time::signed::negative_ruler_ticks(
        &state.project,
        project_window,
        width,
    ) {
        let x = project_window.fraction(tick.frame)? as f32;
        ruler = ruler.children(super::super::timeline_strip::ruler_tick(
            x,
            tick.label,
            tick.bar_start,
            false,
            false,
        ));
    }
    body = body.children([ruler]);
    let source = state.waveforms.get(&clip.asset());
    // Structural edits retain their existing prepared/placement previews. The
    // amplitude path consumes this pane's same resolved events and receipt.
    let prepared = state.audio_clip_waveforms.get(&clip_id);
    let event_source = prepared.and_then(|view| view.event_source.as_ref());
    let live_amplitude = placement.is_none() && operation.is_none_or(is_event_amplitude_edit);
    let frame_source = if live_amplitude {
        waveform_frame::Projection::for_display(
            &state.project,
            &clip,
            source,
            prepared,
            None,
            Some(preview.clone()),
            gain_preview,
        )
    } else {
        None
    };
    let musical_source =
        if live_amplitude && event_source.is_some_and(|source| source.musical_clock.is_some()) {
            waveform_musical_event::Projection::for_display(
                &state.project,
                &clip,
                prepared,
                None,
                gain_preview,
                None,
            )
        } else {
            None
        };
    for event in &preview.events {
        let raw_a = event.start.max(content_bounds(&root).0);
        let raw_b = event.end.min(content_bounds(&root).1);
        if raw_a >= raw_b {
            continue;
        }
        let start = frame_at(raw_a)?;
        let end = frame_at(raw_b)?;
        let Some((visible_start, visible_end)) = root_window.intersect(start, end) else {
            continue;
        };
        let event_id = event.id;
        let event_active = event.active;
        let selected = view.audio_detail.event.selected == Some(event.id);
        let mut element = div()
            .id(("audio-event", event.id))
            .debug_selector(move || format!("audio-event-{}", event_id))
            .absolute()
            .top(px(EVENT_TOP))
            .bottom(px(3.0))
            .left(relative(frame_to_x(visible_start)))
            .w(relative(
                (visible_end - visible_start) as f32 / local.length.max(1) as f32,
            ))
            .overflow_hidden()
            .border_1()
            .border_color(rgb(theme::color(if selected {
                theme::PaletteRole::Secondary
            } else {
                theme::PaletteRole::Border
            })))
            .bg(rgb(theme::color(theme::PaletteRole::Clip)))
            .opacity(if event.active { 1.0 } else { 0.5 })
            .cursor(gpui::CursorStyle::Arrow)
            .on_mouse_move(
                cx.listener(move |view, event: &gpui::MouseMoveEvent, _, cx| {
                    if event.pressed_button.is_some() {
                        return;
                    }
                    let editor = &mut view.audio_detail.event;
                    let content = editor.bounds.is_some_and(|bounds| {
                        event.position.y >= bounds.top() + px(EVENT_TOP + fades::CONTENT_TOP)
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
        element = element.child(
            div()
                .absolute()
                .top_0()
                .left_0()
                .right_0()
                .h(px(handle_height))
                .cursor(gpui::CursorStyle::OpenHand),
        );
        if let Some(pasted) = view
            .audio_detail
            .event
            .pending
            .as_ref()
            .filter(|p| p.owner == owner)
            .and_then(|p| p.waveform.as_ref())
            .filter(|p| event.start >= p.start && event.end <= p.end)
        {
            element = element.child(
                waveform::waveform_source_segment_gain_view_cached(
                    std::sync::Arc::clone(&pasted.waveform),
                    0,
                    visible_start.saturating_sub(pasted.frame_start)
                        ..visible_end.saturating_sub(pasted.frame_start),
                    clip_gain,
                    true,
                    std::rc::Rc::clone(&view.audio_detail.waveform_geometry_cache),
                    ink,
                )
                .debug_selector(move || format!("audio-event-waveform-{event_id}")),
            );
        } else if let Some(placement) = placement {
            if let Some(waveform) = placement.waveform(
                event.id,
                visible_start,
                visible_end,
                std::rc::Rc::clone(&view.audio_detail.waveform_geometry_cache),
                ink,
            ) {
                element = element.child(waveform);
            }
        } else if let Some(original) =
            events.events.iter().find(|e| e.id == event.id).or_else(|| {
                events.events.iter().find(|e| {
                    e.source_start <= event.source_start
                        && event.source_start < e.source_start + e.length()
                })
            })
        {
            let source_raw = prepared_waveform_position(*event, *original, raw_a)?;
            let source_root = frame_at(source_raw)?;
            let source_frame = clip
                .start()
                .checked_add(source_root.saturating_sub(first))?
                .checked_add(visible_start - start)?;
            let end_frame = source_frame.checked_add(visible_end - visible_start)?;
            let fallback = if let Some(prepared) = prepared {
                // The prepared peaks include canonical event gain. Scale only
                // the held or pending difference on this fallback path.
                let gain = if event.gain == original.gain {
                    clip_gain
                } else {
                    clip_gain * (event.gain.linear() / original.gain.linear())
                };
                let waveform = prepared
                    .preview_root
                    .as_ref()
                    .filter(|_| matches!(root.timing, hex_project::AudioClipTiming::Frames))
                    .map_or(&prepared.waveform, |root| &root.waveform);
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
            } else {
                source
                    .filter(|_| events.sources.is_empty())
                    .map(|waveform| WaveformWindow {
                        waveform: Arc::clone(waveform),
                        mapping: WaveformMapping::Clip {
                            clip: clip.clone(),
                            timeline_origin: clip.start(),
                            gain: Some(clip_gain * event.gain.linear()),
                            fade: None,
                        },
                        visible: source_frame..end_frame,
                    })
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
            let waveform_active = clip.active()
                || (frame_window.is_none() && musical_window.is_none() && prepared.is_some());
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
                    displayed.visible.start,
                    displayed.visible.end,
                    Rc::clone(&view.audio_detail.waveform_geometry_cache),
                    None,
                    ink,
                    transient_fade,
                );
                let waveform = waveform::clip_waveform_activity(body, waveform_active)
                    .debug_selector(move || format!("audio-event-waveform-{event_id}"));
                element = element.child(waveform);
            }
        }
        element = element.child(
            div()
                .debug_selector(move || {
                    format!(
                        "audio-event-{}-{}",
                        event_id,
                        if event_active { "active" } else { "inactive" }
                    )
                })
                .absolute()
                .top_0()
                .left(px(3.0))
                .text_xs()
                .text_color(rgb(theme::color(if event.active {
                    theme::PaletteRole::Text
                } else {
                    theme::PaletteRole::Muted
                })))
                .child(theme::text(if event.active {
                    format!("event {}", event.id)
                } else {
                    format!("inactive · event {}", event.id)
                })),
        );
        if event.start >= content_bounds(&root).0 && i128::from(start) >= root_window.start {
            element = element.child(
                div()
                    .absolute()
                    .left_0()
                    .top_0()
                    .bottom_0()
                    .w(px(6.0))
                    .cursor(gpui::CursorStyle::ResizeLeftBracket),
            );
        }
        if event.end <= content_bounds(&root).1
            && root_window
                .end()
                .is_some_and(|last| i128::from(end) <= last)
        {
            element = element.child(
                div()
                    .absolute()
                    .right_0()
                    .top_0()
                    .bottom_0()
                    .w(px(6.0))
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
                preview
                    .sources
                    .iter()
                    .find(|source| Some(&source.id) == path.first())
                    .and_then(|source| super::retained_events(&source.clip, &path[1..]))
                    .and_then(|events| events.events.into_iter().find(|inner| inner.id == *id))
            })
            .map(|inner| inner.gain);
        let display_gain = retained_gain.unwrap_or(event.gain);
        if matches!(operation, Some(AudioEventEdit::SetGain { event: id, .. }) if *id == event_id)
            || (retained_gain.is_some()
                && matches!(operation, Some(AudioEventEdit::SetRetainedGain { .. })))
        {
            element = element.child(
                div()
                    .debug_selector(move || format!("audio-event-gain-value-{event_id}"))
                    .absolute()
                    .top(px(5.0))
                    .right(px(7.0))
                    .text_xs()
                    .bg(rgb(theme::color(theme::PaletteRole::Surface)))
                    .child(theme::text(format!(
                        "{:+.1} db",
                        f64::from(display_gain.millidb()) / 1000.0
                    ))),
            );
        }
        if !view.audio_detail.event.fade_key_held && !view.interaction.time_selection_key_held {
            let gain = display_gain.millidb();
            element = element.child(
                div()
                    .id(("audio-event-gain", event_id))
                    .debug_selector(move || format!("audio-event-gain-{event_id}"))
                    .absolute()
                    .top_0()
                    .left(px(7.0))
                    .right(px(7.0))
                    .h(px(4.0))
                    .when(view.interaction.option_held, |style| {
                        style
                            .cursor(gpui::CursorStyle::ResizeUpDown)
                            .hover(|style| {
                                style.bg(rgb(theme::color(theme::PaletteRole::Secondary)))
                            })
                    })
                    .tooltip(move |_, cx| {
                        cx.new(|_| super::super::waveform::ClipTooltip {
                            kind: crate::tooltips::Kind::control("event gain"),
                            name: format!(
                                "gain {:+.1} db · option-drag · shift for fine",
                                f64::from(gain) / 1000.0
                            ),
                        })
                        .into()
                    }),
            );
        }
        element = element.children(view.event_fade_elements(
            &root,
            *event,
            start..end,
            visible_start..visible_end,
            local.length,
            cx,
        ));
        body = body.child(element);
    }
    let direct_warp_event = markers::direct_event(&root, &clip);
    let scoped_warp = view
        .audio_detail
        .event
        .selected
        .filter(|_| direct_warp_event.is_none())
        .and_then(|event| markers::EventWarp::new(&preview, &root, event));
    let warp = view
        .audio_detail
        .clip_controls
        .pending_warp_settings(clip_id)
        .or_else(|| {
            root.domain
                .warp
                .as_ref()
                .filter(|_| root.domain.warp_enabled)
        });
    let held_marker = view
        .audio_detail
        .event
        .gesture
        .as_ref()
        .and_then(|gesture| {
            if let Kind::WarpMarker {
                source_frame,
                beat,
                event,
            } = gesture.kind
                && gesture.moved
            {
                Some((source_frame, beat, event))
            } else {
                None
            }
        });
    if let Some(event) = direct_warp_event
        && let Some(warp) = warp
    {
        for marker in warp
            .markers
            .iter()
            .skip(1)
            .take(warp.markers.len().saturating_sub(2))
        {
            if held_marker
                .is_some_and(|(source, _, event)| event.is_none() && source == marker.source_frame)
            {
                continue;
            }
            let position = match root.domain.clock {
                hex_project::AudioDomainClock::Beats(_) => Some(marker.beat.raw()),
                hex_project::AudioDomainClock::Frames(_) => transients::event_position(
                    &root,
                    event,
                    marker.source_frame,
                    state.project.tempo_map(),
                ),
            };
            if let Some(frame) = position
                .and_then(frame_at)
                .filter(|frame| root_window.contains(i128::from(*frame)))
            {
                body = body.children([markers::marker_handle(
                    marker.source_frame,
                    None,
                    frame_to_x(frame),
                    EVENT_TOP,
                    true,
                    cx,
                )]);
            }
        }
    }
    if let Some(target) = &scoped_warp {
        let event = Some(target.event.id);
        for marker in target
            .markers
            .iter()
            .skip(1)
            .take(target.markers.len().saturating_sub(2))
        {
            if held_marker.is_some_and(|(source, _, held_event)| {
                held_event == event && source == marker.source_frame
            }) {
                continue;
            }
            if let Some(frame) = target
                .position(marker.beat)
                .and_then(frame_at)
                .filter(|frame| root_window.contains(i128::from(*frame)))
            {
                body = body.children([markers::marker_handle(
                    marker.source_frame,
                    event,
                    frame_to_x(frame),
                    EVENT_TOP,
                    true,
                    cx,
                )]);
            }
        }
    }
    if let Some((source_frame, beat, event)) = held_marker {
        let position = if let Some(event) = event {
            scoped_warp
                .as_ref()
                .filter(|target| target.event.id == event)
                .and_then(|target| target.position(beat))
        } else {
            Some(beat.raw())
        };
        if let Some(frame) = position
            .and_then(frame_at)
            .filter(|frame| root_window.contains(i128::from(*frame)))
        {
            body = body.children([markers::marker_handle(
                source_frame,
                event,
                frame_to_x(frame),
                EVENT_TOP,
                true,
                cx,
            )]);
        }
    }
    if let Some(analysis) = view.audio_detail.event.transients.as_ref()
        && let Some(event) = preview.events.iter().copied().find(|event| {
            event.active
                && view
                    .audio_detail
                    .event
                    .selected
                    .is_none_or(|selected| event.id == selected)
        })
        && transients::supports_root(&root)
    {
        let mut next_x = 0.0;
        let scoped = scoped_warp
            .as_ref()
            .filter(|warp| warp.event.id == event.id);
        let scoped_settings = scoped.map(markers::EventWarp::settings);
        let editable = direct_warp_event.is_some() || scoped.is_some();
        let marker_event = scoped.map(|warp| warp.event.id);
        let step = if editable { 8.0 } else { 3.0 } / width.max(1.0);
        let tempo = state.project.tempo_map();
        for &source in analysis.frames() {
            if editable
                && (held_marker
                    .is_some_and(|(frame, _, event)| event == marker_event && frame == source)
                    || scoped_settings.as_ref().or(warp).is_some_and(|warp| {
                        warp.markers
                            .binary_search_by_key(&source, |m| m.source_frame)
                            .is_ok()
                    })
                    || source <= root.domain.source_offset)
            {
                continue;
            }
            let position = if let Some((scoped, settings)) = scoped.zip(scoped_settings.as_ref()) {
                settings
                    .beat_for_source_frame(source)
                    .ok()
                    .and_then(|beat| scoped.position(beat))
            } else {
                transients::event_position(&root, event, source, tempo)
            };
            let Some(position) = position.filter(|position| {
                *position >= content_bounds(&root).0 && *position < content_bounds(&root).1
            }) else {
                continue;
            };
            let Some(frame) =
                frame_at(position).filter(|frame| root_window.contains(i128::from(*frame)))
            else {
                continue;
            };
            let x = frame_to_x(frame);
            if x < next_x {
                continue;
            }
            next_x = x + step;
            if editable {
                body = body.children([markers::marker_handle(
                    source,
                    marker_event,
                    x,
                    EVENT_TOP,
                    false,
                    cx,
                )]);
                continue;
            }
            body = body.child(
                div()
                    .debug_selector(|| "audio-event-transient".into())
                    .absolute()
                    .left(relative(x))
                    .top(px(EVENT_TOP))
                    .w(px(1.0))
                    .h(px(6.0))
                    .bg(rgb(theme::color(theme::PaletteRole::Muted))),
            );
        }
    }
    // One bounded grid above the opaque event bodies, using the same light
    // painter as Arrangement. It has no hit handlers and retains edge cursors.
    if let Some(grid) =
        super::super::tracks::clip_grid_layer(&grid, viewport.start, viewport.end()?)
    {
        let x = project_window.fraction(i128::from(viewport.start))? as f32;
        let length = viewport.length as f64 / project_window.length.max(1) as f64;
        body = body.child(
            div()
                .absolute()
                .top(px(25.0))
                .bottom(px(3.0))
                .left(relative(x))
                .w(relative(length as f32))
                .children([grid.debug_selector(|| "audio-event-musical-grid".into())]),
        );
    }
    for (index, line) in negative_grid.iter().enumerate() {
        let x = project_window.fraction(line.frame)? as f32;
        body = body.child(
            div()
                .debug_selector(move || format!("audio-event-negative-grid-{index}"))
                .absolute()
                .top(px(25.0))
                .bottom(px(3.0))
                .left(relative(x))
                .w(px(if line.bar_start { 1.5 } else { 1.0 }))
                .bg(rgb(theme::color(theme::PaletteRole::Grid))),
        );
    }
    for (index, (a, b)) in intersections.into_iter().enumerate() {
        let a = frame_at(a.max(content_bounds(&root).0))?;
        let b = frame_at(b.min(content_bounds(&root).1))?;
        if let Some((a, b)) = root_window.intersect(a, b) {
            body = body.child(
                div()
                    .debug_selector(move || format!("audio-event-overlap-{index}"))
                    .absolute()
                    .top(px(25.0))
                    .bottom(px(3.0))
                    .left(relative(frame_to_x(a)))
                    .w(relative((b - a) as f32 / local.length.max(1) as f32))
                    .bg(rgb(theme::color(theme::PaletteRole::Secondary)))
                    .opacity(0.72),
            );
        }
    }
    let selected_range = match view
        .audio_detail
        .event
        .gesture
        .as_ref()
        .and_then(|g| g.operation.as_ref())
    {
        Some(AudioEventEdit::MoveRange {
            start,
            end,
            destination,
        }) => Some((*destination, *destination + (*end - *start))),
        _ => view.audio_detail.event.range,
    };
    let placed_range = placement
        .zip(operation)
        .and_then(|(preview, operation)| preview.range(operation));
    let selected_range = placed_range.or_else(|| {
        selected_range.and_then(|(a, b)| Some((display_position(a)?, display_position(b)?)))
    });
    if let Some((a, b)) = selected_range.filter(|(a, b)| a < b) {
        let a = frame_at(a)?;
        let b = frame_at(b)?;
        if let Some((a, b)) = root_window.intersect(a, b) {
            body = body.child(
                div()
                    .debug_selector(|| "audio-event-time-selection".into())
                    .absolute()
                    .top(px(EVENT_RULER_HEIGHT))
                    .bottom_0()
                    .left(relative(frame_to_x(a)))
                    .w(relative((b - a) as f32 / local.length.max(1) as f32))
                    .bg(rgb(theme::time_selection_fill()))
                    .opacity(theme::TIME_SELECTION_OPACITY)
                    .child(
                        div()
                            .id("audio-event-range-handle")
                            .absolute()
                            .top_0()
                            .left_0()
                            .right_0()
                            .h(relative(RANGE_HANDLE_FRACTION))
                            .debug_selector(|| "audio-event-range-handle".into())
                            .cursor(gpui::CursorStyle::OpenHand)
                            .hover(|style| style.bg(rgb(theme::color(theme::PaletteRole::Text)))),
                    ),
            );
        }
    }
    let cursor = match placed_range {
        Some((start, _)) => frame_at(start)?,
        None => frame_at(display_position(
            view.audio_detail
                .event
                .cursor
                .min(canonical_root.domain.clock.length()),
        )?)?,
    };
    if root_window.contains(i128::from(cursor)) {
        body = body.child(
            div()
                .debug_selector(|| "audio-event-cursor".into())
                .absolute()
                .top_0()
                .bottom_0()
                .left(relative(frame_to_x(cursor)))
                .w(px(1.0))
                .bg(rgb(theme::color(theme::PaletteRole::Primary))),
        );
    }
    body = body.children(view.audio_play_start_marker(
        &root,
        root_window,
        placement.map_or(0, |p| p.origin_shift()),
        render_window,
        cx,
    ));
    if view.uses_sibling_playback_overlay() {
        let slots = Rc::clone(&view.playback_subviews.slots);
        let color = theme::color(theme::PaletteRole::Secondary);
        body = body.child(
            canvas(
                move |bounds, window, _| {
                    if let Ok(mut slots) = slots.try_borrow_mut() {
                        slots.audio_detail_playhead =
                            Some(super::super::playback_subviews::AudioDetailPlayheadSlot {
                                selector: "audio-playback-position",
                                bounds,
                                clip_mask: window.content_mask().bounds,
                                color,
                                clamp_right_edge: false,
                            });
                    }
                },
                |_, _, _, _| (),
            )
            .absolute()
            .inset_0(),
        );
    } else if let Some(position) = view
        .audio_playhead_root_position()
        .and_then(display_position)
        .and_then(frame_at)
        .filter(|frame| root_window.contains(i128::from(*frame)))
    {
        body = body.child(
            div()
                .debug_selector(|| "audio-playback-position".into())
                .absolute()
                .top_0()
                .bottom_0()
                .left(relative(frame_to_x(position)))
                .w(px(1.0))
                .bg(rgb(theme::color(theme::PaletteRole::Secondary))),
        );
    }
    let entity = cx.entity();
    body = body.child(
        canvas(
            |_, _, _| (),
            move |bounds, _, window, cx| {
                entity.update(cx, |view, cx| {
                    let changed = view.audio_detail.event.bounds != Some(bounds);
                    view.audio_detail.event.bounds = Some(bounds);
                    if changed {
                        view.audio_detail.event.gesture = None;
                        cx.notify();
                    }
                });
                // Existing geometry tracking above may end a stale gesture;
                // the lease witness itself only reads current held state.
                let view = entity.read(cx);
                view.renew_audio_pan(false, bounds, window, entity.entity_id());
                if let Some(gesture) = view.audio_detail.event.gesture.as_ref()
                    && view.audio_detail.focus.is_focused(window)
                {
                    window.renew_pointer_capture(
                        entity.entity_id(),
                        view.audio_event_pointer_cursor(gesture.kind),
                    );
                }
            },
        )
        .absolute()
        .inset_0(),
    );
    body = body.on_mouse_down(
        MouseButton::Left,
        cx.listener(|view, event: &gpui::MouseDownEvent, window, cx| {
            if view.edit_pending() || !view.event_context_current() {
                return;
            }
            let Some(position) =
                view.event_pointer_position(f32::from(event.position.x), event.modifiers.platform)
            else {
                return;
            };
            view.advance_selection_intent();
            view.audio_detail.focus.focus(window);
            let Some((clip_id, root, _)) = view.event_context() else {
                return;
            };
            let Some(state) = view.state.as_ref() else {
                return;
            };
            let Some(clip) = state.project.clip(clip_id) else {
                return;
            };
            let Some(bounds) = view.audio_detail.event.bounds else {
                return;
            };
            let local_y = f32::from(event.position.y - bounds.origin.y);
            if event.click_count == 2
                && !view.interaction.time_selection_key_held
                && !view.audio_detail.event.fade_key_held
                && (EVENT_TOP..EVENT_TOP + 9.0).contains(&local_y)
                && markers::direct_event(&root, clip).is_some()
                && let Some(position) = view.event_hit_position(&root, f32::from(event.position.x))
            {
                view.insert_event_warp_marker_at(position);
                cx.stop_propagation();
                cx.notify();
                return;
            }
            let ruler = (0.0..EVENT_RULER_HEIGHT).contains(&local_y);
            let target = if ruler {
                RangeSelectionTarget::Paint
            } else {
                let Some(target) = RangeSelectionZones::new(
                    f32::from(bounds.size.height) - EVENT_RULER_HEIGHT,
                    0.0,
                )
                .and_then(|zones| {
                    zones.target(local_y - EVENT_RULER_HEIGHT, true, event.modifiers.shift)
                }) else {
                    return;
                };
                target
            };
            let Ok(events) = clip.editable_audio_events() else {
                return;
            };
            let raw = view.event_hit_position(&root, f32::from(event.position.x));
            let hit = raw.and_then(|raw| {
                events
                    .events
                    .iter()
                    .find(|e| e.start <= raw && raw < e.end)
                    .copied()
            });
            let range_hit = view
                .audio_detail
                .event
                .range
                .filter(|(a, b)| raw.is_some_and(|raw| *a <= raw && raw < *b));
            let kind = if view.interaction.time_selection_key_held {
                Kind::Select
            } else if target == RangeSelectionTarget::Move && range_hit.is_some() {
                if let Some((start, end)) = range_hit {
                    if let Ok(limits) = state.project.audio_event_drag_bounds(clip_id, start, end) {
                        Kind::FreeRangeMove { start, end, limits }
                    } else {
                        Kind::RangeMove { start, end }
                    }
                } else {
                    Kind::Select
                }
            } else if ruler || event.modifiers.shift || hit.is_none() {
                Kind::Select
            } else if let Some(hit) = hit {
                let Some(local) = view.event_root_window(&root) else {
                    return;
                };
                let bounds = view.audio_detail.event.bounds;
                let width = bounds.map_or(1.0, |b| f32::from(b.size.width));
                let offset = bounds.map_or(0.0, |b| f32::from(event.position.x - b.origin.x));
                let x = |raw: u64| {
                    root.root_frame_at(raw, state.project.tempo_map())
                        .ok()
                        .and_then(|frame| local.fraction(i128::from(frame)))
                        .unwrap_or(0.0) as f32
                        * width
                };
                if hit.start >= content_bounds(&root).0
                    && root
                        .root_frame_at(hit.start, state.project.tempo_map())
                        .is_ok_and(|frame| i128::from(frame) >= local.start)
                    && (offset - x(hit.start)).abs() <= 6.0
                {
                    Kind::Leading(hit)
                } else if hit.end <= content_bounds(&root).1
                    && root
                        .root_frame_at(hit.end, state.project.tempo_map())
                        .is_ok_and(|frame| local.end().is_some_and(|end| i128::from(frame) <= end))
                    && (offset - x(hit.end)).abs() <= 6.0
                {
                    Kind::Trailing(hit)
                } else if event.modifiers.alt
                    && !view.audio_detail.event.fade_key_held
                    && (EVENT_RULER_HEIGHT..EVENT_RULER_HEIGHT + 5.0).contains(&local_y)
                {
                    let target = if let Some((path, id)) = view
                        .audio_detail
                        .event
                        .retained_selection
                        .as_ref()
                        .filter(|(path, _)| {
                            path.first() == Some(&hit.source)
                                && view.audio_detail.event.selected == Some(hit.id)
                        }) {
                        let Some(inner) = super::retained_events(clip, path).and_then(|events| {
                            events.events.into_iter().find(|event| event.id == *id)
                        }) else {
                            return;
                        };
                        inner
                    } else {
                        hit
                    };
                    Kind::Gain {
                        event: target,
                        origin_y: f32::from(event.position.y),
                        last_y: f32::from(event.position.y),
                        value: f64::from(target.gain.millidb()),
                    }
                } else if target == RangeSelectionTarget::Move && event.modifiers.alt {
                    Kind::Duplicate {
                        event: hit,
                        limits: state
                            .project
                            .audio_event_drag_bounds(clip_id, hit.start, hit.end)
                            .ok(),
                    }
                } else if target == RangeSelectionTarget::Move {
                    if let Ok(limits) = state
                        .project
                        .audio_event_drag_bounds(clip_id, hit.start, hit.end)
                    {
                        Kind::FreeMove { event: hit, limits }
                    } else {
                        Kind::Move(hit)
                    }
                } else {
                    Kind::Select
                }
            } else {
                Kind::Select
            };
            if !view.capture_audio_event_pointer(kind, window, cx) {
                return;
            }
            if !matches!(kind, Kind::Gain { .. })
                || view.audio_detail.event.selected != hit.map(|event| event.id)
                || view
                    .audio_detail
                    .event
                    .retained_selection
                    .as_ref()
                    .is_some_and(|(path, _)| {
                        hit.is_none_or(|event| path.first() != Some(&event.source))
                    })
            {
                view.audio_detail.event.retained_selection = None;
            }
            if matches!(kind, Kind::Select) {
                view.audio_detail.event.range = Some((position, position));
                view.audio_detail.event.selected = None;
            } else if !matches!(kind, Kind::RangeMove { .. } | Kind::FreeRangeMove { .. }) {
                view.audio_detail.event.range = None;
                view.audio_detail.event.selected = hit.map(|event| event.id);
            }
            view.audio_detail.event.cursor = position;
            view.audio_detail.event.gesture = Some(Gesture {
                pointer_x: f32::from(event.position.x),
                origin_x: f32::from(event.position.x),
                moved: false,
                anchor: if matches!(kind, Kind::Select) {
                    position
                } else {
                    raw.unwrap_or(position)
                },
                kind,
                placement: None,
                operation: None,
            });
            cx.stop_propagation();
            cx.notify();
        }),
    );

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
            let events = super::retained_events(&root.clip, &path[1..])?;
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
                    "src",
                    "select retained source events · / toggles activation",
                    ("audio-retained-source", 0),
                )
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
                        waveform::button("↑", "parent retained source", ("audio-retained-up", 0))
                            .debug_selector(|| "audio-retained-up".into())
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.audio_detail.focus.focus(window);
                                view.event_retained_depth(false);
                                cx.notify();
                            })),
                    )
                    .child(
                        waveform::button(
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
                        waveform::button("↓", "open retained source", ("audio-retained-down", 0))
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
                            .text_color(rgb(theme::color(theme::PaletteRole::SecondaryText)))
                            .child(theme::text(label.clone())),
                    )
                    .child(
                        waveform::button(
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
    let grid = view.audio_detail.event.grid;
    let toolbar = div()
        .h(px(22.0))
        .flex_shrink_0()
        .flex()
        .items_center()
        .gap_1()
        .child(
            waveform::button("✂", "split audio event · e", ("audio-event-split", 0)).on_click(
                cx.listener(|view, _, window, cx| {
                    view.audio_detail.focus.focus(window);
                    view.event_split();
                    cx.notify();
                }),
            ),
        )
        .child(
            waveform::button(
                "−",
                "delete audio event or time range",
                ("audio-event-delete", 0),
            )
            .on_click(cx.listener(|view, _, window, cx| {
                view.audio_detail.focus.focus(window);
                view.event_delete();
                cx.notify();
            })),
        )
        .child(
            waveform::button(
                grid.label(),
                "event grid · cmd+4 toggle · hold cmd to invert snap",
                ("audio-event-grid", 0),
            )
            .w(px(72.0))
            .on_click(cx.listener(|view, _, window, cx| {
                view.audio_detail.focus.focus(window);
                view.audio_detail.event.grid = view.audio_detail.event.grid.toggled();
                view.audio_detail.event.gesture = None;
                cx.notify();
            })),
        )
        .child(
            waveform::button(
                "+",
                "zoom audio events · cmd+plus",
                ("audio-event-zoom-in", 0),
            )
            .on_click(cx.listener(|view, _, window, cx| {
                view.audio_detail.focus.focus(window);
                view.event_zoom(true);
                cx.notify();
            })),
        )
        .child(
            waveform::button(
                "−",
                "zoom out audio events · cmd+minus",
                ("audio-event-zoom-out", 0),
            )
            .on_click(cx.listener(|view, _, window, cx| {
                view.audio_detail.focus.focus(window);
                view.event_zoom(false);
                cx.notify();
            })),
        )
        .child(view.zoom_fit_button(super::super::zoom_fit::Target::Audio, false, cx))
        .child(view.zoom_fit_button(super::super::zoom_fit::Target::Audio, true, cx))
        .children(retained_controls)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_xs()
                .text_color(rgb(theme::color(theme::PaletteRole::Muted)))
                .child(theme::text(
                    "drag ruler for time · drag event to move · cmd for free",
                )),
        );
    let body = body.children(view.time_selection_cursor_layer());
    let root = div()
        .id("audio-event-editor")
        .debug_selector(|| "audio-event-editor".into())
        .track_focus(&view.audio_detail.focus)
        .key_context("hex_audio_events")
        .min_w_0()
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .child(toolbar)
        .children(view.audio_loop_ruler(cx))
        .child(body)
        .on_action(cx.trace(|view, _: &super::super::ToggleSnapGrid, _, cx| {
            view.audio_detail.event.grid = if view.audio_detail.event.grid == SnapGrid::Off {
                SnapGrid::Adaptive
            } else {
                SnapGrid::Off
            };
            view.audio_detail.event.gesture = None;
            cx.stop_propagation();
            cx.notify();
        }))
        .on_action(cx.trace(|view, _: &super::super::MoveLeft, window, cx| {
            view.event_nudge(false, false, window.modifiers().platform);
            cx.stop_propagation();
            cx.notify();
        }))
        .on_action(cx.trace(|view, _: &super::super::MoveRight, window, cx| {
            view.event_nudge(true, false, window.modifiers().platform);
            cx.stop_propagation();
            cx.notify();
        }))
        .on_action(cx.trace(|view, _: &super::super::TrimLeft, window, cx| {
            view.event_nudge(false, true, window.modifiers().platform);
            cx.stop_propagation();
            cx.notify();
        }))
        .on_action(cx.trace(|view, _: &super::super::TrimRight, window, cx| {
            view.event_nudge(true, true, window.modifiers().platform);
            cx.stop_propagation();
            cx.notify();
        }))
        .on_action(
            cx.trace(|view, _: &super::super::DuplicateAudioEvent, _, cx| {
                view.duplicate_selected_event();
                cx.stop_propagation();
                cx.notify();
            }),
        )
        .on_action(cx.trace(|view, _: &super::super::DuplicateClip, _, cx| {
            view.event_duplicate();
            cx.stop_propagation();
            cx.notify();
        }))
        .on_action(
            cx.trace(|view, _: &super::super::SelectAllMidiNotes, _, cx| {
                view.event_select_all();
                cx.stop_propagation();
                cx.notify();
            }),
        )
        .on_action(
            cx.trace(|view, _: &super::super::InsertTimeSelection, _, cx| {
                view.event_paste(true);
                cx.stop_propagation();
                cx.notify();
            }),
        )
        .on_action(
            cx.trace(|view, _: &super::super::CopyTimeSelection, _, cx| {
                view.event_copy(false);
                cx.stop_propagation();
                cx.notify();
            }),
        )
        .on_action(cx.trace(|view, _: &super::super::CutTimeSelection, _, cx| {
            view.event_copy(true);
            cx.stop_propagation();
            cx.notify();
        }))
        .on_action(
            cx.trace(|view, _: &super::super::PasteTimeSelection, _, cx| {
                view.event_paste(false);
                cx.stop_propagation();
                cx.notify();
            }),
        )
        .on_action(cx.trace(|view, _: &super::super::DeleteClip, _, cx| {
            if !view.selection_delete_blocked() {
                view.event_delete();
            }
            cx.stop_propagation();
            cx.notify();
        }))
        .on_action(cx.trace(|view, _: &super::super::SplitClip, _, cx| {
            view.event_split();
            cx.stop_propagation();
            cx.notify();
        }))
        .on_action(cx.trace(|view, _: &super::super::ZoomIn, _, cx| {
            view.event_zoom(true);
            cx.stop_propagation();
            cx.notify();
        }))
        .on_action(cx.trace(|view, _: &super::super::ZoomOut, _, cx| {
            view.event_zoom(false);
            cx.stop_propagation();
            cx.notify();
        }))
        .on_action(cx.trace(|view, _: &super::super::FitTimeline, _, cx| {
            view.audio_fit_all();
            cx.stop_propagation();
            cx.notify();
        }))
        .on_action(cx.trace(|view, _: &super::super::PanTimelineLeft, _, cx| {
            view.event_pan(false);
            cx.stop_propagation();
            cx.notify();
        }))
        .on_action(cx.trace(|view, _: &super::super::PanTimelineRight, _, cx| {
            view.event_pan(true);
            cx.stop_propagation();
            cx.notify();
        }))
        .on_action(cx.trace(|view, _: &super::super::CancelDragOrStop, _, cx| {
            if view.locked_play_start_drag_active() {
                cx.propagate();
                return;
            }
            if !view.cancel_audio_loop_gesture() {
                view.advance_selection_intent();
                view.audio_detail.event.gesture = None;
                view.audio_detail.event.range = None;
                view.sync_held_play_start_audition();
            }
            cx.stop_propagation();
            cx.notify();
        }));
    Some(root)
}

// The sidecar is the accepted, event-composed root (not the original asset).
// Preview pieces therefore refer back to the current event's destination there.
pub(super) fn prepared_waveform_position(
    event: AudioEvent,
    original: AudioEvent,
    visible: u64,
) -> Option<u64> {
    original
        .start
        .checked_add(event.source_start.saturating_sub(original.source_start))?
        .checked_add(visible.checked_sub(event.start)?)
}
