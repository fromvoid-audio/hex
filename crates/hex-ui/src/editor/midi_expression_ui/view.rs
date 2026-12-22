//! GPUI rendering and pointer handlers for MIDI CC, pitch bend, and MPE expression lanes.
use super::*;
use crate::editor::EditorView;
use crate::theme;
use gpui::{
    Bounds, Context as ViewContext, Div, MouseButton, MouseDownEvent, ScrollWheelEvent, canvas,
    div, fill, point, prelude::*, px, rgb, size,
};
use hex_project::Command;
use hex_session::service::Request;

#[derive(Clone)]
struct NoteExprVisual {
    x_ratio: f32,
    end_x_ratio: f32,
    start_raw: u64,
    duration_raw: u64,
    expression: NoteExpression,
    points: Vec<NoteExpressionPoint>,
    selected: bool,
}

impl EditorView {
    pub(in crate::editor) fn expression_mode_tabs(&self, cx: &mut ViewContext<Self>) -> Div {
        let active_theme = theme::ActiveTheme::get(cx);
        let active = self.midi_editor.velocity.mode;
        let tab = |id: &'static str,
                   label: &'static str,
                   target: ExpressionLaneMode,
                   active_match: bool| {
            div()
                .id(id)
                .debug_selector(move || id.into())
                .cursor_pointer()
                .px_1()
                .rounded_sm()
                .text_xs()
                .bg(rgb(active_theme.color(if active_match {
                    theme::PaletteRole::Primary
                } else {
                    theme::PaletteRole::Surface
                })))
                .text_color(rgb(active_theme.color(if active_match {
                    theme::PaletteRole::Background
                } else {
                    theme::PaletteRole::Muted
                })))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |view, _, _, cx| {
                        view.midi_editor.velocity.mode = target;
                        view.midi_editor.velocity.cancel_value_state();
                        cx.stop_propagation();
                        cx.notify();
                    }),
                )
                .child(theme::text(label))
        };
        let mpe_target = if active.is_mpe_note_mode() {
            active
        } else {
            ExpressionLaneMode::NotePitch
        };
        div().flex().items_center().gap_1().pt_0p5().children([
            tab(
                "midi-lane-vel",
                "vel",
                ExpressionLaneMode::Velocity,
                active == ExpressionLaneMode::Velocity,
            ),
            tab(
                "midi-lane-cc1",
                "cc1",
                ExpressionLaneMode::Cc1,
                active == ExpressionLaneMode::Cc1,
            ),
            tab(
                "midi-lane-cc74",
                "cc74",
                ExpressionLaneMode::Cc74,
                active == ExpressionLaneMode::Cc74,
            ),
            tab(
                "midi-lane-bend",
                "bend",
                ExpressionLaneMode::PitchBend,
                active == ExpressionLaneMode::PitchBend,
            ),
            tab(
                "midi-lane-mpe",
                "mpe",
                mpe_target,
                active.is_mpe_note_mode(),
            ),
        ])
    }

    pub(in crate::editor) fn expression_mode_controls(
        &self,
        clip: ClipId,
        cx: &mut ViewContext<Self>,
    ) -> Div {
        let active_theme = theme::ActiveTheme::get(cx);
        let mode = self.midi_editor.velocity.mode;
        if mode.is_mpe_note_mode() {
            let sub = |id: &'static str, label: &'static str, target: ExpressionLaneMode| {
                let selected = mode == target;
                div()
                    .id(id)
                    .debug_selector(move || id.into())
                    .cursor_pointer()
                    .px_1()
                    .text_color(rgb(active_theme.color(if selected {
                        theme::PaletteRole::Primary
                    } else {
                        theme::PaletteRole::Muted
                    })))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |view, _, _, cx| {
                            view.midi_editor.velocity.mode = target;
                            cx.stop_propagation();
                            cx.notify();
                        }),
                    )
                    .child(theme::text(label))
            };
            return div().flex().items_center().gap_1().text_xs().children([
                sub("midi-mpe-pitch", "pitch", ExpressionLaneMode::NotePitch),
                sub("midi-mpe-timbre", "timbre", ExpressionLaneMode::NoteTimbre),
                sub("midi-mpe-press", "press", ExpressionLaneMode::NotePressure),
            ]);
        }
        let point_count = mode
            .clip_lane_kind()
            .and_then(|kind| {
                self.state
                    .as_ref()?
                    .project
                    .midi_source(clip)?
                    .expression_lane(kind)
                    .map(|lane| lane.points.len())
            })
            .unwrap_or(0);
        let enabled = !self.edit_pending() && point_count > 0;
        div()
            .flex()
            .items_center()
            .gap_1()
            .text_xs()
            .child(theme::text(format!("{point_count} pts")))
            .child(
                div()
                    .id("midi-expression-clear")
                    .debug_selector(|| "midi-expression-clear".into())
                    .cursor_pointer()
                    .px_1()
                    .text_color(rgb(active_theme.color(if enabled {
                        theme::PaletteRole::Text
                    } else {
                        theme::PaletteRole::Muted
                    })))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |view, _, _, cx| {
                            if !view.edit_pending()
                                && let Some(kind) = view.midi_editor.velocity.mode.clip_lane_kind()
                            {
                                view.enqueue(Request::Edit(Command::from(
                                    hex_project::MidiCommand::SetMidiExpressionLane {
                                        clip,
                                        kind,
                                        points: Vec::new(),
                                    },
                                )));
                            }
                            cx.stop_propagation();
                            cx.notify();
                        }),
                    )
                    .child(theme::text("clear")),
            )
    }

    pub(in crate::editor) fn expression_lane_canvas(
        &self,
        clip: ClipId,
        cx: &mut ViewContext<Self>,
    ) -> Option<gpui::Stateful<Div>> {
        let state = self.state.as_ref()?;
        let source = state.project.midi_source(clip)?;
        let mode = self.midi_editor.velocity.mode;
        let beat_start = self.midi_editor.piano_beat_start;
        let beat_span = self.midi_editor.piano_beat_span.raw();
        let source_length = source.source_length().raw();
        let entity = cx.entity();

        let lane_points: Vec<MidiLanePoint> = mode
            .clip_lane_kind()
            .and_then(|kind| source.expression_lane(kind))
            .map(|lane| lane.points.clone())
            .unwrap_or_default();

        let note_visuals: Vec<NoteExprVisual> = if mode.is_mpe_note_mode() && beat_span > 0 {
            let selection = self.midi_editor.selection.shared_ids();
            source
                .notes()
                .iter()
                .filter_map(|note| {
                    let start_raw = i128::from(note.start().raw());
                    let end_raw = start_raw.saturating_add(i128::from(note.duration().raw()));
                    let view_end = beat_start.saturating_add(i128::from(beat_span));
                    if end_raw < beat_start || start_raw > view_end {
                        return None;
                    }
                    let x_ratio = ((start_raw - beat_start) as f64 / beat_span as f64) as f32;
                    let end_x_ratio = ((end_raw - beat_start) as f64 / beat_span as f64) as f32;
                    let (expression, points) = self
                        .displayed_note_expression(clip, note.id())
                        .map(|(expr, pts)| (expr, pts.to_vec()))
                        .unwrap_or_else(|| (note.expression(), note.expression_points().to_vec()));
                    Some(NoteExprVisual {
                        x_ratio,
                        end_x_ratio,
                        start_raw: note.start().raw(),
                        duration_raw: note.duration().raw(),
                        expression,
                        points,
                        selected: selection.binary_search(&note.id()).is_ok(),
                    })
                })
                .collect()
        } else {
            Vec::new()
        };

        let active_theme = theme::ActiveTheme::get(cx);
        let paint_points = lane_points.clone();
        let paint_notes = note_visuals.clone();

        Some(
            div()
                .id("midi-expression-lane")
                .debug_selector(|| "midi-expression-lane".into())
                .relative()
                .flex_1()
                .h_full()
                .min_w_0()
                .overflow_hidden()
                .bg(rgb(active_theme.color(theme::PaletteRole::Background)))
                .track_focus(&self.midi_editor.focus)
                .key_context("hex_midi")
                .child(
                    canvas(
                        |bounds, window, _| {
                            window.insert_hitbox(bounds, gpui::HitboxBehavior::Normal)
                        },
                        move |bounds, _hitbox, window, cx| {
                            let paint_theme = theme::ActiveTheme::get(cx);
                            let width = f32::from(bounds.size.width);
                            let height = f32::from(bounds.size.height);
                            if !width.is_finite()
                                || !height.is_finite()
                                || width < 1.0
                                || height <= LANE_VERTICAL_PADDING_PX * 2.0
                            {
                                return;
                            }
                            let mut quad = |x: f32, y: f32, w: f32, h: f32, color: u32| {
                                if w > 0.0 && h > 0.0 {
                                    window.paint_quad(fill(
                                        Bounds::new(
                                            point(bounds.origin.x + px(x), bounds.origin.y + px(y)),
                                            size(px(w), px(h)),
                                        ),
                                        rgb(color),
                                    ));
                                }
                            };

                            // Reference guide lines (centerline highlighted for bipolar lanes).
                            let border = paint_theme.color(theme::PaletteRole::Border);
                            let muted = paint_theme.color(theme::PaletteRole::Muted);
                            let primary = paint_theme.color(theme::PaletteRole::Primary);
                            let top_y = LANE_VERTICAL_PADDING_PX;
                            let mid_y = height * 0.5;
                            let bot_y = height - LANE_VERTICAL_PADDING_PX;
                            quad(0.0, top_y, width, 1.0, border);
                            quad(
                                0.0,
                                mid_y,
                                width,
                                1.0,
                                if mode.is_bipolar() { muted } else { border },
                            );
                            quad(0.0, bot_y, width, 1.0, border);

                            if let Some(kind) = mode.clip_lane_kind() {
                                let mut prev_xy: Option<(f32, f32)> = None;
                                for pt in &paint_points {
                                    let raw = i128::from(pt.beat.raw());
                                    let x = ((raw - beat_start) as f64 / beat_span.max(1) as f64)
                                        as f32
                                        * width;
                                    let Some(y) = y_for_lane_value(kind, pt.value, height) else {
                                        continue;
                                    };
                                    if let Some((px_prev, py_prev)) = prev_xy {
                                        let seg_x = px_prev.clamp(0.0, width);
                                        let seg_w = (x.clamp(0.0, width) - seg_x).max(0.0);
                                        if seg_w > 0.0 {
                                            quad(seg_x, py_prev, seg_w, 1.5, primary);
                                        }
                                    }
                                    if x >= -4.0 && x <= width + 4.0 {
                                        let stem_top =
                                            if mode.is_bipolar() { y.min(mid_y) } else { y };
                                        let stem_bottom = if mode.is_bipolar() {
                                            y.max(mid_y)
                                        } else {
                                            bot_y
                                        };
                                        quad(
                                            x.clamp(0.0, (width - 1.0).max(0.0)),
                                            stem_top,
                                            1.0,
                                            (stem_bottom - stem_top).max(1.0),
                                            primary,
                                        );
                                        quad(
                                            (x - 3.0).clamp(0.0, width),
                                            (y - 3.0).clamp(0.0, height),
                                            6.0,
                                            6.0,
                                            primary,
                                        );
                                    }
                                    prev_xy = Some((x, y));
                                }
                            } else if mode.is_mpe_note_mode() {
                                for note in &paint_notes {
                                    let Some(y) = y_for_note_expr(mode, note.expression, height)
                                    else {
                                        continue;
                                    };
                                    let x = (note.x_ratio * width).clamp(0.0, width);
                                    let end_x = (note.end_x_ratio * width).clamp(0.0, width);
                                    let color = if note.selected { primary } else { muted };
                                    let stem_top = if mode.is_bipolar() { y.min(mid_y) } else { y };
                                    let stem_bottom = if mode.is_bipolar() {
                                        y.max(mid_y)
                                    } else {
                                        bot_y
                                    };
                                    quad(
                                        x,
                                        stem_top,
                                        1.0,
                                        (stem_bottom - stem_top).max(1.0),
                                        color,
                                    );
                                    quad(
                                        (x - 3.0).max(0.0),
                                        y - 2.0,
                                        6.0_f32.min(width - x + 3.0),
                                        4.0,
                                        color,
                                    );
                                    // Paint continuous per-note expression curve across [start, end].
                                    if note.points.is_empty() {
                                        let span_w = (end_x - x).max(0.0);
                                        if span_w > 0.0 {
                                            quad(x, y, span_w, 1.5, color);
                                        }
                                    } else {
                                        let mut prev: Option<(f32, f32)> = None;
                                        for pt in &note.points {
                                            let pt_raw = i128::from(note.start_raw.saturating_add(
                                                pt.offset.raw().min(note.duration_raw),
                                            ));
                                            let px_x = ((pt_raw - beat_start) as f64
                                                / beat_span.max(1) as f64)
                                                as f32
                                                * width;
                                            let pt_expr = NoteExpression {
                                                pitch_offset_cents: pt.pitch_offset_cents,
                                                timbre: pt.timbre,
                                                pressure: pt.pressure,
                                            };
                                            let Some(py_y) = y_for_note_expr(mode, pt_expr, height)
                                            else {
                                                continue;
                                            };
                                            if let Some((lx, ly)) = prev {
                                                let steps = ((px_x - lx).abs() / 4.0)
                                                    .ceil()
                                                    .clamp(1.0, 32.0)
                                                    as usize;
                                                for s in 0..steps {
                                                    let t0 = s as f32 / steps as f32;
                                                    let t1 = (s + 1) as f32 / steps as f32;
                                                    let sx =
                                                        (lx + (px_x - lx) * t0).clamp(0.0, width);
                                                    let ex =
                                                        (lx + (px_x - lx) * t1).clamp(0.0, width);
                                                    let sy = ly + (py_y - ly) * ((t0 + t1) * 0.5);
                                                    quad(sx, sy, (ex - sx).max(1.0), 1.5, color);
                                                }
                                            }
                                            if px_x >= -4.0 && px_x <= width + 4.0 {
                                                quad(
                                                    (px_x - 2.5).clamp(0.0, width),
                                                    (py_y - 2.5).clamp(0.0, height),
                                                    5.0,
                                                    5.0,
                                                    color,
                                                );
                                            }
                                            prev = Some((px_x, py_y));
                                        }
                                        if let Some((lx, ly)) = prev {
                                            let tail_x = lx.clamp(0.0, width);
                                            let tail_w = (end_x - tail_x).max(0.0);
                                            if tail_w > 0.0 {
                                                quad(tail_x, ly, tail_w, 1.5, color);
                                            }
                                        }
                                    }
                                }
                            }

                            let wheel = entity.clone();
                            window.on_mouse_event(move |event: &ScrollWheelEvent, phase, _, cx| {
                                if !phase.capture() || !bounds.contains(&event.position) {
                                    return;
                                }
                                let delta =
                                    -f32::from(event.physical_delta().pixel_delta(px(80.0)).y);
                                if !delta.is_finite() || delta == 0.0 {
                                    return;
                                }
                                cx.stop_propagation();
                                wheel.update(cx, |view, cx| {
                                    if view.zoom_piano_wheel_at(
                                        [
                                            f32::from(bounds.origin.x),
                                            f32::from(bounds.origin.y),
                                            width,
                                            height,
                                        ],
                                        f32::from(event.position.x),
                                        delta,
                                    ) {
                                        cx.notify();
                                    }
                                });
                            });

                            let down = entity.clone();
                            window.on_mouse_event(
                                move |event: &MouseDownEvent, phase, window, cx| {
                                    if !phase.bubble() || !bounds.contains(&event.position) {
                                        return;
                                    }
                                    if event.button != MouseButton::Left
                                        && event.button != MouseButton::Right
                                    {
                                        return;
                                    }
                                    let local_x = f32::from(event.position.x - bounds.origin.x);
                                    let local_y = f32::from(event.position.y - bounds.origin.y);
                                    let is_remove =
                                        event.button == MouseButton::Right || event.modifiers.alt;
                                    down.update(cx, |view, cx| {
                                        if view.edit_pending() || view.has_blocking_overlay() {
                                            return;
                                        }
                                        view.midi_editor.focus.focus(window);
                                        view.handle_expression_lane_click(ExpressionLaneClick {
                                            clip,
                                            mode,
                                            local_x,
                                            local_y,
                                            width,
                                            height,
                                            beat_start,
                                            beat_span,
                                            source_length,
                                            is_remove,
                                        });
                                        cx.stop_propagation();
                                        cx.notify();
                                    });
                                },
                            );
                        },
                    )
                    .absolute()
                    .inset_0(),
                ),
        )
    }

    pub(in crate::editor) fn handle_expression_lane_click(&mut self, click: ExpressionLaneClick) {
        let ExpressionLaneClick {
            clip,
            mode,
            local_x,
            local_y,
            width,
            height,
            beat_start,
            beat_span,
            source_length,
            is_remove,
        } = click;
        let Some(state) = self.state.as_ref() else {
            return;
        };
        let Some(source) = state.project.midi_source(clip) else {
            return;
        };
        if let Some(kind) = mode.clip_lane_kind() {
            let Some(beat) = beat_for_x(local_x, width, beat_start, beat_span, source_length)
            else {
                return;
            };
            let hit_beats = ((f64::from(POINT_HIT_RADIUS_PX) / f64::from(width.max(1.0)))
                * beat_span as f64)
                .round()
                .max(1.0) as u64;
            let existing = source
                .expression_lane(kind)
                .map(|lane| lane.points.as_slice())
                .unwrap_or(&[]);
            if is_remove {
                if let Some(points) = remove_nearest_lane_point(existing, beat, hit_beats) {
                    self.enqueue(Request::Edit(Command::from(
                        hex_project::MidiCommand::SetMidiExpressionLane { clip, kind, points },
                    )));
                }
                return;
            }
            let Some(value) = lane_value_for_y(kind, local_y, height) else {
                return;
            };
            let channel = source
                .notes()
                .first()
                .map_or(0, hex_project::MidiNote::channel);
            let point_count = source
                .expression_lanes()
                .iter()
                .map(|lane| lane.points.len())
                .sum();
            let Some(points) =
                upsert_lane_point(existing, beat, channel, value, hit_beats, point_count)
            else {
                self.status = "MIDI expression point limit reached for this source".into();
                return;
            };
            self.enqueue(Request::Edit(Command::from(
                hex_project::MidiCommand::SetMidiExpressionLane { clip, kind, points },
            )));
        } else if mode.is_mpe_note_mode() && beat_span > 0 {
            let Some(clicked_beat) =
                beat_for_x(local_x, width, beat_start, beat_span, source_length)
            else {
                return;
            };
            let hit_beats = ((f64::from(POINT_HIT_RADIUS_PX) / f64::from(width.max(1.0)))
                * beat_span as f64)
                .round()
                .max(1.0) as u64;
            let selection = self.midi_editor.selection.shared_ids();
            let target_note = if selection.len() > 1 {
                self.status = "select a single note to edit per-note expression".into();
                return;
            } else if let Some(&selected_id) = selection.first() {
                let Some(note) = source.notes().iter().find(|n| n.id() == selected_id) else {
                    self.status = "selected note no longer exists in this clip".into();
                    return;
                };
                let note_start = note.start().raw();
                let note_end = note_start.saturating_add(note.duration().raw());
                if clicked_beat.raw().saturating_add(hit_beats) < note_start
                    || clicked_beat.raw() > note_end.saturating_add(hit_beats)
                {
                    self.status = "click within the selected note to edit its expression".into();
                    return;
                }
                note
            } else {
                let mut matches: Vec<&hex_project::MidiNote> = source
                    .notes()
                    .iter()
                    .filter(|note| {
                        let start = note.start().raw();
                        let end = start.saturating_add(note.duration().raw());
                        clicked_beat.raw().saturating_add(hit_beats) >= start
                            && clicked_beat.raw() <= end.saturating_add(hit_beats)
                    })
                    .collect();
                if matches.len() > 1 {
                    self.status =
                        "overlapping notes · select one note to edit per-note expression".into();
                    return;
                }
                let Some(note) = matches.pop() else {
                    return;
                };
                note
            };
            let note_id = target_note.id();
            let note_duration = target_note.duration();
            let offset = BeatTime::from_raw(
                clicked_beat
                    .raw()
                    .saturating_sub(target_note.start().raw())
                    .min(note_duration.raw()),
            );
            let (current_expr, current_points) = self
                .displayed_note_expression(clip, note_id)
                .map(|(expr, pts)| (expr, pts.to_vec()))
                .unwrap_or_else(|| {
                    (
                        target_note.expression(),
                        target_note.expression_points().to_vec(),
                    )
                });
            let (updated_expr, updated_points) = if is_remove {
                remove_note_expression_point(current_expr, &current_points, offset, mode, hit_beats)
            } else {
                let Some(next) = note_expr_for_y(mode, current_expr, local_y, height) else {
                    return;
                };
                match upsert_note_expression_point(
                    current_expr,
                    &current_points,
                    offset,
                    note_duration,
                    mode,
                    next,
                    hit_beats,
                ) {
                    Ok(result) => result,
                    Err(reason) => {
                        self.error = Some(reason.into());
                        return;
                    }
                }
            };
            if updated_expr != current_expr || updated_points != current_points {
                let preview = crate::editor::midi_pending_drag::Frozen::NoteExpression {
                    note: note_id,
                    expression: updated_expr,
                    points: updated_points.clone(),
                };
                let command = Command::from(hex_project::MidiCommand::SetMidiNoteExpression {
                    clip,
                    note: note_id,
                    expression: updated_expr,
                    points: updated_points,
                });
                self.submit_midi_drag_preview(clip, preview, command);
            }
        }
    }
}
