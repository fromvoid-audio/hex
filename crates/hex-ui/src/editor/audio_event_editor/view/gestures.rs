//! Pointer hit-testing for audio event gestures and keyboard action bindings.

use super::super::*;
use super::{
    EVENT_HEADER_HEIGHT, EVENT_RULER_HEIGHT, EVENT_TOP, EVENT_TRIM_BOTTOM, gain_strip_contains,
};
use crate::diagnostics::ActionTraceContext as _;
use gpui::{Context, Div, MouseButton, Stateful, prelude::*};

pub(super) fn attach_pointer_handlers(
    body: Stateful<Div>,
    cx: &mut Context<EditorView>,
) -> Stateful<Div> {
    body.on_mouse_down(
        MouseButton::Left,
        cx.listener(|view, event: &gpui::MouseDownEvent, window, cx| {
            if view.edit_pending() || !view.event_context_current() {
                return;
            }
            if let Some(inline) = &mut view.audio_detail.event.inline {
                inline.drag = None;
            }
            let Some(position) = view
                .event_pointer_position(f32::from(event.position.x), event.modifiers.secondary())
            else {
                return;
            };
            view.advance_audio_event_selection_intent();
            view.audio_detail.focus.focus(window);
            let Some((clip_id, root, _)) = view.event_context() else {
                return;
            };
            let Some(state) = view.state.as_ref() else {
                return;
            };
            let Some(clip) = state.project.editable_audio_clip(clip_id) else {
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
            if !(0.0..f32::from(bounds.size.height)).contains(&local_y) {
                return;
            }
            let ruler = local_y < EVENT_RULER_HEIGHT;
            let in_header = (EVENT_TOP..EVENT_TOP + EVENT_HEADER_HEIGHT).contains(&local_y);
            let can_move = in_header && !event.modifiers.shift;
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
            let header = hit.filter(|_| {
                !view.interaction.time_selection_key_held
                    && !view.audio_detail.event.fade_key_held
                    && !event.modifiers.alt
                    && (event.modifiers.shift || event.modifiers.secondary())
                    && in_header
            });
            let range_hit = view
                .audio_detail
                .event
                .range
                .filter(|(a, b)| raw.is_some_and(|raw| *a <= raw && raw < *b));
            let kind = if view.interaction.time_selection_key_held {
                Kind::Select
            } else if can_move
                && range_hit.is_some()
                && header.is_none()
                && !(event.modifiers.alt && event.modifiers.secondary())
            {
                if let Some((start, end)) = range_hit {
                    if let Ok(limits) = state.project.audio_event_drag_bounds(clip_id, start, end) {
                        Kind::FreeRangeMove { start, end, limits }
                    } else {
                        Kind::RangeMove { start, end }
                    }
                } else {
                    Kind::Select
                }
            } else if let Some(hit) = hit.filter(|_| !ruler) {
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
                let bounds_content = content_bounds(&root);
                let visible_x_start = x(hit.start.max(bounds_content.0)).clamp(0.0, width);
                let visible_x_end = x(hit.end.min(bounds_content.1)).clamp(0.0, width);
                let trim_width = crate::editor::trim::handle_width(visible_x_end - visible_x_start);
                let leading = trim_width > 0.
                    && hit.start >= bounds_content.0
                    && root
                        .root_frame_at(hit.start, state.project.tempo_map())
                        .is_ok_and(|frame| i128::from(frame) >= local.start)
                    && (offset - x(hit.start)).abs() <= trim_width;
                let trailing = trim_width > 0.
                    && hit.end <= bounds_content.1
                    && root
                        .root_frame_at(hit.end, state.project.tempo_map())
                        .is_ok_and(|frame| local.end().is_some_and(|end| i128::from(frame) <= end))
                    && (offset - x(hit.end)).abs() <= trim_width;
                let gain = event.modifiers.alt
                    && !view.audio_detail.event.fade_key_held
                    && gain_strip_contains(local_y, offset, visible_x_start, visible_x_end);
                // Shift+Option still paints time outside the fine gain strip.
                if event.modifiers.shift && event.modifiers.alt && !gain {
                    Kind::Select
                } else if leading || trailing {
                    if !(EVENT_TOP..=EVENT_TOP + EVENT_TRIM_BOTTOM).contains(&local_y) {
                        Kind::Select
                    } else if leading {
                        Kind::Leading(hit)
                    } else {
                        Kind::Trailing(hit)
                    }
                } else if let Some(hit) = header {
                    Kind::Header {
                        event: hit,
                        modifiers: event.modifiers,
                        limits: state
                            .project
                            .audio_event_drag_bounds(clip_id, hit.start, hit.end)
                            .ok(),
                    }
                } else if event.modifiers.shift && !gain {
                    Kind::Select
                } else if event.modifiers.alt && event.modifiers.secondary() {
                    if can_move {
                        Kind::Move {
                            event: hit,
                            limits: None,
                            duplicate: false,
                        }
                    } else {
                        Kind::Slide(hit)
                    }
                } else if gain {
                    let gain_target = if let Some((path, id)) = view
                        .audio_detail
                        .event
                        .retained_selection
                        .as_ref()
                        .filter(|(path, _)| {
                            path.first() == Some(&hit.source)
                                && view.audio_detail.event.selected == Some(hit.id)
                        }) {
                        let Some(inner) = retained_events(clip, path).and_then(|events| {
                            events.events.into_iter().find(|event| event.id == *id)
                        }) else {
                            return;
                        };
                        inner
                    } else {
                        hit
                    };
                    let (move_event, move_limits) = if can_move {
                        (
                            Some(hit),
                            state
                                .project
                                .audio_event_drag_bounds(clip_id, hit.start, hit.end)
                                .ok(),
                        )
                    } else {
                        (None, None)
                    };
                    Kind::Gain {
                        event: gain_target,
                        move_event,
                        move_limits,
                        origin_y: f32::from(event.position.y),
                        last_y: f32::from(event.position.y),
                        value: f64::from(gain_target.gain.millidb()),
                    }
                } else if can_move {
                    Kind::Move {
                        event: hit,
                        limits: state
                            .project
                            .audio_event_drag_bounds(clip_id, hit.start, hit.end)
                            .ok(),
                        duplicate: event.modifiers.alt,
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
                view.audio_detail.event.select_only(None);
            } else if !matches!(
                kind,
                Kind::RangeMove { .. } | Kind::FreeRangeMove { .. } | Kind::Header { .. }
            ) && let Some(hit) = hit
            {
                view.audio_detail.event.focus_event(hit.id);
            }
            view.audio_detail.event.cursor = position;
            view.audio_detail.event.gesture = Some(Gesture {
                pointer_x: f32::from(event.position.x),
                origin_x: f32::from(event.position.x),
                moved: false,
                anchor: if matches!(kind, Kind::Select)
                    || matches!(kind, Kind::Header {modifiers, ..} if modifiers.shift)
                {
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
    )
}

pub(in crate::editor::audio_event_editor) fn attach_edit_actions(
    root: Stateful<Div>,
    cx: &mut Context<EditorView>,
) -> Stateful<Div> {
    root.on_action(cx.trace(
        |view, _: &crate::editor::ToggleObjectTimeSelection, _, cx| {
            view.toggle_event_selection();
            cx.stop_propagation();
            cx.notify();
        },
    ))
    .on_action(cx.trace(|view, _: &crate::editor::MoveLeft, window, cx| {
        view.event_nudge(false, false, window.modifiers().secondary());
        cx.stop_propagation();
        cx.notify();
    }))
    .on_action(cx.trace(|view, _: &crate::editor::MoveRight, window, cx| {
        view.event_nudge(true, false, window.modifiers().secondary());
        cx.stop_propagation();
        cx.notify();
    }))
    .on_action(cx.trace(|view, _: &crate::editor::TrimLeft, window, cx| {
        view.event_nudge(false, true, window.modifiers().secondary());
        cx.stop_propagation();
        cx.notify();
    }))
    .on_action(cx.trace(|view, _: &crate::editor::TrimRight, window, cx| {
        view.event_nudge(true, true, window.modifiers().secondary());
        cx.stop_propagation();
        cx.notify();
    }))
    .on_action(cx.trace(
        |view, _: &crate::editor::DuplicateTracksWithoutClips, _, cx| {
            view.loop_selected_events();
            cx.stop_propagation();
            cx.notify();
        },
    ))
    .on_action(
        cx.trace(|view, _: &crate::editor::DuplicateAudioEvent, _, cx| {
            view.duplicate_selected_event();
            cx.stop_propagation();
            cx.notify();
        }),
    )
    .on_action(cx.trace(|view, _: &crate::editor::DuplicateClip, _, cx| {
        view.event_duplicate();
        cx.stop_propagation();
        cx.notify();
    }))
    .on_action(
        cx.trace(|view, _: &crate::editor::SelectAllMidiNotes, _, cx| {
            view.event_select_all();
            cx.stop_propagation();
            cx.notify();
        }),
    )
    .on_action(
        cx.trace(|view, _: &crate::editor::InsertTimeSelection, _, cx| {
            view.event_paste(true);
            cx.stop_propagation();
            cx.notify();
        }),
    )
    .on_action(
        cx.trace(|view, _: &crate::editor::CopyTimeSelection, _, cx| {
            view.event_copy(false);
            cx.stop_propagation();
            cx.notify();
        }),
    )
    .on_action(
        cx.trace(|view, _: &crate::editor::CutTimeSelection, _, cx| {
            view.event_copy(true);
            cx.stop_propagation();
            cx.notify();
        }),
    )
    .on_action(
        cx.trace(|view, _: &crate::editor::PasteTimeSelection, _, cx| {
            view.event_paste(false);
            cx.stop_propagation();
            cx.notify();
        }),
    )
    .on_action(
        cx.trace(|view, _: &crate::editor::PasteOverSelection, _, cx| {
            view.event_fill();
            cx.stop_propagation();
            cx.notify();
        }),
    )
    .on_action(cx.trace(|view, _: &crate::editor::DeleteClip, _, cx| {
        if !view.selection_delete_blocked() {
            view.event_delete();
        }
        cx.stop_propagation();
        cx.notify();
    }))
    .on_action(cx.trace(|view, _: &crate::editor::SplitClip, _, cx| {
        view.event_split();
        cx.stop_propagation();
        cx.notify();
    }))
}

pub(super) fn attach_actions(root: Stateful<Div>, cx: &mut Context<EditorView>) -> Stateful<Div> {
    attach_edit_actions(root, cx)
        .on_action(cx.trace(|view, _: &crate::editor::ToggleSnapGrid, _, cx| {
            view.audio_detail.event.grid = if view.audio_detail.event.grid == SnapGrid::Off {
                SnapGrid::Adaptive
            } else {
                SnapGrid::Off
            };
            view.audio_detail.event.gesture = None;
            cx.stop_propagation();
            cx.notify();
        }))
        .on_action(cx.trace(|view, _: &crate::editor::ZoomIn, _, cx| {
            view.event_zoom(true);
            cx.stop_propagation();
            cx.notify();
        }))
        .on_action(cx.trace(|view, _: &crate::editor::ZoomOut, _, cx| {
            view.event_zoom(false);
            cx.stop_propagation();
            cx.notify();
        }))
        .on_action(cx.trace(|view, _: &crate::editor::FitTimeline, _, cx| {
            view.audio_fit_all();
            cx.stop_propagation();
            cx.notify();
        }))
        .on_action(cx.trace(|view, _: &crate::editor::PanTimelineLeft, _, cx| {
            view.event_pan(false);
            cx.stop_propagation();
            cx.notify();
        }))
        .on_action(
            cx.trace(|view, _: &crate::editor::PanTimelineRight, _, cx| {
                view.event_pan(true);
                cx.stop_propagation();
                cx.notify();
            }),
        )
        .on_action(
            cx.trace(|view, _: &crate::editor::CancelDragOrStop, _, cx| {
                if view.locked_play_start_drag_active() {
                    cx.propagate();
                    return;
                }
                if !view.cancel_audio_loop_gesture() {
                    view.advance_audio_event_selection_intent();
                    if view.audio_detail.event.gesture.take().is_none() {
                        view.audio_detail.event.select_only(None);
                        view.audio_detail.event.range = None;
                    }
                    view.sync_held_play_start_audition();
                    view.reconcile_gain_audition();
                }
                cx.stop_propagation();
                cx.notify();
            }),
        )
}
