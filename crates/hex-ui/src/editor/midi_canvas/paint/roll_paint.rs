//! Piano-roll grid, note, preview, marquee, and marker canvas painting.
use super::*;
use gpui::{App, Pixels};

pub(super) fn paint_roll_content(
    input: RollPaintInput,
    bounds: Bounds<Pixels>,
    hitbox: &gpui::Hitbox,
    window: &mut Window,
    cx: &mut App,
) -> Option<(crate::editor::midi_stroke::StrokeContext, BeatTime)> {
    let RollPaintInput {
        ghosts,
        references,
        selection_edges,
        entity,
        clip_id,
        clip_len,
        revision,
        generation,
        selection_epoch,
        beat_start,
        beat_span,
        pitch,
        grid,
        canvas_scene,
        draw_overwrite,
        draw_selected,
        draw_primary,
        draw_previews,
        draw_groups,
        draw_timing,
        draw_stroke,
        draw_creation,
        draw_live_recorded,
        draw_marquee,
        draw_marker,
        draw_step,
        draw_time,
        draw_pitch_locked,
        draw_mode,
        steps,
        draw_hit_cycle,
        drag_cursor,
        hover_allowed,
    } = input;
    let width = f32::from(bounds.size.width);
    let height = f32::from(bounds.size.height);
    let row_height = pitch.row_height_pixels(height)?;
    if width <= 0.0 {
        return None;
    }
    let active_theme = theme::ActiveTheme::get(cx);
    entity.read(cx).renew_midi_marquee_pointer(
        false,
        crate::editor::midi_stroke::CanvasBounds {
            x: f32::from(bounds.origin.x),
            y: f32::from(bounds.origin.y),
            width,
            height,
        },
        clip_id,
        entity.entity_id(),
        window,
    );
    entity.read(cx).renew_midi_note_pointer(
        crate::editor::midi_stroke::CanvasBounds {
            x: f32::from(bounds.origin.x),
            y: f32::from(bounds.origin.y),
            width,
            height,
        },
        clip_id,
        entity.entity_id(),
        window,
    );
    entity.read(cx).renew_midi_time_selection_capture(
        crate::editor::midi_stroke::CanvasBounds {
            x: f32::from(bounds.origin.x),
            y: f32::from(bounds.origin.y),
            width,
            height,
        },
        clip_id,
        entity.entity_id(),
        window,
    );
    entity.read(cx).renew_piano_pan_capture(
        crate::editor::midi_stroke::CanvasBounds {
            x: f32::from(bounds.origin.x),
            y: f32::from(bounds.origin.y),
            width,
            height,
        },
        clip_id,
        entity.entity_id(),
        window,
    );
    entity.read(cx).renew_midi_creation_capture(
        crate::editor::midi_stroke::CanvasBounds {
            x: f32::from(bounds.origin.x),
            y: f32::from(bounds.origin.y),
            width,
            height,
        },
        clip_id,
        entity.entity_id(),
        window,
    );
    let marquee_context = crate::editor::midi_selection::MarqueeContext {
        scene: canvas_scene.key(),
        bounds: crate::editor::midi_stroke::CanvasBounds {
            x: f32::from(bounds.origin.x),
            y: f32::from(bounds.origin.y),
            width,
            height,
        },
        selection_epoch,
    };
    let marquee = draw_marquee
        .as_ref()
        .filter(|m| m.is_current(marquee_context));
    let draw_selected = marquee.map_or(draw_selected, |m| m.highlighted());
    let draw_marquee = marquee.map(|m| m.rectangle());
    let pointer = window.mouse_position();
    let hovered = if hover_allowed && hitbox.is_hovered(window) {
        canvas_scene.hover(
            f32::from(pointer.x - bounds.origin.x),
            f32::from(pointer.y - bounds.origin.y),
            width,
            height,
            draw_hit_cycle,
            &draw_selected,
        )
    } else {
        None
    };
    if let Some(cursor) = drag_cursor {
        window.set_cursor_style(cursor, hitbox);
    } else if let Some(target) = hovered {
        let cursor = if draw_mode {
            gpui::CursorStyle::Crosshair
        } else {
            match target.kind {
                midi_drag::HitKind::Move => gpui::CursorStyle::OpenHand,
                midi_drag::HitKind::ResizeLeading => gpui::CursorStyle::ResizeLeft,
                midi_drag::HitKind::ResizeTrailing => gpui::CursorStyle::ResizeRight,
            }
        };
        window.set_cursor_style(cursor, hitbox);
    } else if hover_allowed {
        window.set_cursor_style(
            if draw_mode || window.modifiers().secondary() {
                gpui::CursorStyle::Crosshair
            } else {
                gpui::CursorStyle::Arrow
            },
            hitbox,
        );
    }
    if let Some((first, last)) = draw_time {
        let end = beat_start.saturating_add(i128::from(beat_span.raw()));
        let first = i128::from(first).max(beat_start);
        let last = i128::from(last).min(end);
        if first < last {
            let left = ((first - beat_start) as f64 / beat_span.raw() as f64) as f32 * width;
            let right = ((last - beat_start) as f64 / beat_span.raw() as f64) as f32 * width;
            window.paint_quad(fill(
                Bounds::new(
                    point(bounds.origin.x + px(left), bounds.origin.y),
                    size(px(right - left), bounds.size.height),
                ),
                gpui::Hsla::from(rgb(theme::time_selection_fill(active_theme)))
                    .opacity(theme::TIME_SELECTION_OPACITY),
            ));
        }
    }
    let quad_bounds = |x: f32, y: f32, w: f32, h: f32| {
        let left = x.max(0.0);
        let top = y.max(0.0);
        let right = (x + w).min(width);
        let bottom = (y + h).min(height);
        (right > left && bottom > top).then(|| {
            Bounds::new(
                point(bounds.origin.x + px(left), bounds.origin.y + px(top)),
                size(px(right - left), px(bottom - top)),
            )
        })
    };
    let quad = |window: &mut Window, x, y, w, h, color| {
        if let Some(bounds) = quad_bounds(x, y, w, h) {
            window.paint_quad(fill(bounds, rgb(color)));
        }
    };
    let note_quad = |x: f32, y: f32, w: f32, h: f32, (leading, trailing), color: gpui::Hsla| {
        if steps {
            let inset = (w * 0.2_f32).min(1.5);
            let bounds = quad_bounds(x + inset, y + 0.5, w - 2. * inset, h - 1.)?;
            return Some(fill(bounds, color).corner_radii(px(2.)));
        }
        let bounds = quad_bounds(x, y, w, h)?;
        // Clipping a note at the view edge reveals its body.
        let left = px(if leading { NOTE_CORNER_RADIUS } else { 0.0 });
        let right = px(if trailing { NOTE_CORNER_RADIUS } else { 0.0 });
        let corners = Corners {
            top_left: left,
            bottom_left: left,
            top_right: right,
            bottom_right: right,
        }
        .clamp_radii_for_quad_size(bounds.size);
        Some(fill(bounds, color).corner_radii(corners))
    };
    for (row, note) in pitch
        .coverage()
        .rev()
        .filter(|&p| pitch.contains(p))
        .enumerate()
    {
        let Some(top) = pitch.note_top(note) else {
            continue;
        };
        let y = top.max(0.0) * height;
        quad(
            window,
            0.0,
            y,
            width,
            1.0,
            if row % 6 == 0 {
                active_theme.color(theme::PaletteRole::Border)
            } else {
                active_theme.color(theme::PaletteRole::Grid)
            },
        );
    }
    let raw_span = beat_span.raw();
    let scale = window.scale_factor();
    let step = grid.step_raw().unwrap_or(BeatTime::ONE.raw()).max(1);
    if let Some(ticks) = crate::editor::midi_viewport_grid::ticks(beat_start, raw_span, step, 256) {
        let grid_step = i128::from(step);
        // Include the partial step at the left edge when scrolled between ticks.
        let first = if steps && ticks.stride == 1 && beat_start.rem_euclid(grid_step) != 0 {
            -1
        } else {
            0
        };
        for index in first..256_i128 {
            let beat = ticks.first + index * i128::from(ticks.stride);
            if beat > ticks.last {
                break;
            }
            let raw = beat.saturating_mul(grid_step);
            let x = (raw.saturating_sub(beat_start) as f64 / raw_span as f64) as f32 * width;
            // Draw only resolvable cells. The normal timeline grid remains
            // legible when the view is too wide for individual steps.
            let cell_width = (step as f64 / raw_span as f64) as f32 * width;
            if steps && ticks.stride == 1 && cell_width >= 5. {
                let strong = raw.rem_euclid(i128::from(BeatTime::ONE.raw())) == 0;
                let ink = gpui::Hsla::from(rgb(active_theme.color(theme::PaletteRole::Text)))
                    .opacity(if strong { 0.145 } else { 0.072 });
                for lane in pitch.coverage() {
                    let Some(top) = pitch.note_top(lane) else {
                        continue;
                    };
                    if let Some(cell) = quad_bounds(
                        x + 1.5,
                        top * height + 1.5,
                        cell_width - 3.,
                        row_height - 3.,
                    ) {
                        #[cfg(all(test, feature = "ui-test-support"))]
                        window.record_debug_bounds("midi-step-cell", cell);
                        window.paint_quad(fill(cell, ink).corner_radii(px(2.)));
                    }
                }
            }
            let style = theme::grid_line_style(
                active_theme,
                crate::editor::midi_viewport_grid::emphasis(raw, raw_span, width),
                false,
                scale,
            );
            if let Some(line) = quad_bounds(x, 0.0, style.width, height) {
                window.paint_quad(fill(line, style.color));
            }
        }
    }
    let note_band = |normalized_top: f32| {
        let top = normalized_top * height;
        let bottom = top + row_height;
        if top >= 0.0 && bottom <= height + 0.001 {
            (
                top + NOTE_ROW_INSET,
                (row_height - 2.0 * NOTE_ROW_INSET).max(1.0),
            )
        } else {
            let top = top.max(0.0);
            let visible = (bottom.min(height) - top).max(0.0);
            let inset = NOTE_ROW_INSET.min((visible - 1.0).max(0.0) * 0.5);
            (top + inset, visible - 2.0 * inset)
        }
    };
    if let Some(references) = references {
        let color =
            gpui::Hsla::from(rgb(active_theme.color(theme::PaletteRole::Text))).opacity(0.18);
        for rect in references.iter() {
            let (y, h) = note_band(rect.y);
            if let Some(body) = note_quad(
                rect.x * width,
                y,
                rect.width * width,
                h,
                (true, true),
                color,
            ) {
                #[cfg(all(test, feature = "ui-test-support"))]
                window.record_debug_bounds("midi-reference-note", body.bounds);
                window.paint_quad(body);
            }
        }
    }
    // Keep these out of the hit index and draw editable notes on top.
    let accent = gpui::Hsla::from(rgb(active_theme.color(theme::PaletteRole::Secondary)));
    for rect in ghosts
        .iter()
        .filter_map(|n| canvas_scene.insert_geometry(*n))
    {
        let (y, h) = note_band(rect.y);
        if let Some(body) = note_quad(
            rect.x * width,
            y,
            rect.width * width,
            h,
            (true, true),
            accent.opacity(0.30),
        ) {
            #[cfg(all(test, feature = "ui-test-support"))]
            window.record_debug_bounds("midi-generator-ghost", body.bounds);
            window.paint_quad(
                body.border_widths(px(1.))
                    .border_color(accent.opacity(0.85)),
            );
        }
    }
    let insert_prefix = draw_stroke
        .as_ref()
        .map(|s| s.source_prefix)
        .or_else(|| draw_creation.map(|(_, prefix)| prefix))
        .unwrap_or(0);
    let velocity_meter = |window: &mut Window,
                          note: crate::editor::midi_scene::NoteGeometry,
                          x: f32,
                          y: f32,
                          w: f32,
                          h: f32| {
        if steps && note.leading_edge_visible && w >= 8. && h >= 7. {
            let level = (h - 4.) * f32::from(note.velocity) / 127.;
            quad(
                window,
                x + 3.,
                y + h - 2. - level,
                2.,
                level,
                active_theme.color(theme::PaletteRole::Background),
            );
        }
    };
    for note in canvas_scene.notes() {
        if draw_selected.binary_search(&note.id).is_ok()
            || draw_stroke
                .as_ref()
                .is_some_and(|stroke| stroke.removed.binary_search(&note.id).is_ok())
            || draw_previews.iter().any(|(id, _, _)| *id == note.id)
            || draw_groups.iter().any(|(originals, gesture)| {
                !gesture.is_copy()
                    && originals
                        .binary_search_by_key(&note.id, |item| item.id)
                        .is_ok()
            })
        {
            continue;
        }
        let Some(note) = crate::editor::midi_note_overwrite::retained_geometry(
            &canvas_scene,
            *note,
            draw_overwrite.as_ref(),
            insert_prefix,
        ) else {
            continue;
        };
        let Some((x, right)) = crate::editor::midi_scene::pixel_bounds(note, width) else {
            continue;
        };
        let (y, note_height) = note_band(note.y);
        let w = right - x;
        let color = rgb(active_theme.color(if note.active {
            theme::PaletteRole::Secondary
        } else {
            theme::PaletteRole::Muted
        }));
        let ends = (note.leading_edge_visible, note.trailing_edge_visible);
        if let Some(body) = note_quad(x, y, w, note_height, ends, color.into()) {
            let stroke = px(1.0_f32.min(note_height));
            window.paint_quad(
                body.border_widths(Edges {
                    top: stroke,
                    bottom: stroke,
                    left: px(if w >= 3.0 && ends.0 { 1.0 } else { 0.0 }),
                    right: px(if w >= 3.0 && ends.1 { 1.0 } else { 0.0 }),
                })
                .border_color(rgb(active_theme.color(theme::PaletteRole::Background))),
            );
            velocity_meter(window, note, x, y, w, note_height);
        }
    }
    for id in draw_selected.iter().copied() {
        if draw_previews
            .iter()
            .any(|(preview_id, _, _)| *preview_id == id)
            || draw_stroke
                .as_ref()
                .is_some_and(|stroke| stroke.removed.binary_search(&id).is_ok())
            || draw_groups.iter().any(|(originals, gesture)| {
                !gesture.is_copy() && originals.binary_search_by_key(&id, |item| item.id).is_ok()
            })
        {
            continue;
        }
        let Some(note) = canvas_scene.note(id) else {
            continue;
        };
        let Some(note) = crate::editor::midi_note_overwrite::retained_geometry(
            &canvas_scene,
            note,
            draw_overwrite.as_ref(),
            insert_prefix,
        ) else {
            continue;
        };
        let Some((x, right)) = crate::editor::midi_scene::pixel_bounds(note, width) else {
            continue;
        };
        let (y, note_height) = note_band(note.y);
        let w = right - x;
        let color = rgb(active_theme.color(if note.active {
            theme::PaletteRole::Primary
        } else {
            theme::PaletteRole::Muted
        }));
        let ends = (note.leading_edge_visible, note.trailing_edge_visible);
        if let Some(body) = note_quad(x, y, w, note_height, ends, color.into()) {
            let accent = px(if draw_primary == Some(id) {
                2.0_f32.min(note_height)
            } else {
                0.0
            });
            window.paint_quad(
                body.border_widths(Edges {
                    top: accent,
                    bottom: accent,
                    left: px(if w >= 3.0 && ends.0 { 1.0 } else { 0.0 }),
                    right: px(if w >= 3.0 && ends.1 { 1.0 } else { 0.0 }),
                })
                .border_color(rgb(active_theme.color(theme::PaletteRole::Text))),
            );
            velocity_meter(window, note, x, y, w, note_height);
        }
    }

    for (index, mut note) in draw_stroke
        .iter()
        .flat_map(|stroke| stroke.inserted.iter().copied())
        .chain(draw_creation.map(|(note, _)| note))
        .enumerate()
    {
        let Some(duration) = draw_overwrite
            .as_ref()
            .map_or(Some(note.duration), |preview| {
                preview.authored_duration(index)
            })
        else {
            continue;
        };
        note.duration = duration;
        if let Some(rect) = canvas_scene.rebased_insert_geometry(note, insert_prefix) {
            let x = rect.x * width;
            let right = (rect.x + rect.width) * width;
            let (y, note_height) = note_band(rect.y);
            let start = i128::from(note.start.raw()) - i128::from(insert_prefix);
            let end = start + i128::from(note.duration.raw());
            let ends = (
                start >= beat_start,
                end <= beat_start + i128::from(raw_span),
            );
            let color = rgb(active_theme.color(theme::PaletteRole::Primary));
            if let Some(body) = note_quad(x, y, right - x, note_height, ends, color.into()) {
                window.paint_quad(body);
            }
        }
    }
    for &(note, held) in &draw_live_recorded {
        if let Some(rect) = canvas_scene.insert_geometry(note) {
            let x = rect.x * width;
            let right = (rect.x + rect.width) * width;
            let (y, note_height) = note_band(rect.y);
            let start = i128::from(note.start.raw());
            let end = start + i128::from(note.duration.raw());
            let ends = (
                start >= beat_start,
                end <= beat_start + i128::from(raw_span),
            );
            let color = gpui::Hsla::from(rgb(active_theme.color(theme::PaletteRole::Recording)))
                .opacity(if held { 1.0 } else { 0.8 });
            if let Some(body) = note_quad(x, y, right - x, note_height, ends, color) {
                window.paint_quad(body);
            }
        }
    }
    for &(id, item, prefix) in &draw_previews {
        if let Some(note) = canvas_scene.rebased_preview_geometry(id, item, prefix)
            && let Some((x, right)) = crate::editor::midi_scene::pixel_bounds(note, width)
        {
            let (y, note_height) = note_band(note.y);
            let ends = (note.leading_edge_visible, note.trailing_edge_visible);
            let color = rgb(active_theme.color(
                if canvas_scene.note(id).is_some_and(|n| !n.active) {
                    theme::PaletteRole::Muted
                } else if draw_selected.binary_search(&id).is_ok() {
                    theme::PaletteRole::Primary
                } else {
                    theme::PaletteRole::Secondary
                },
            ));
            if let Some(body) = note_quad(x, y, right - x, note_height, ends, color.into()) {
                window.paint_quad(body);
            }
        }
    }

    for (originals, gesture) in &draw_groups {
        for (index, original) in originals.iter().enumerate() {
            let Some(mut preview) = gesture.preview(original.id) else {
                continue;
            };
            let Some(duration) = (if gesture.source_prefix() > 0 {
                Some(BeatTime::from_raw(preview.duration))
            } else {
                draw_overwrite
                    .as_ref()
                    .map_or(Some(BeatTime::from_raw(preview.duration)), |plan| {
                        plan.authored_duration(index)
                    })
            }) else {
                continue;
            };
            preview.duration = duration.raw();
            let Some(note) = canvas_scene.rebased_preview_geometry(
                original.id,
                NotePreview {
                    start: preview.start,
                    duration: preview.duration,
                    pitch: preview.pitch,
                },
                gesture.source_prefix(),
            ) else {
                continue;
            };
            if let Some((x, right)) = crate::editor::midi_scene::pixel_bounds(note, width) {
                let (y, note_height) = note_band(note.y);
                let ends = (note.leading_edge_visible, note.trailing_edge_visible);
                let color = rgb(active_theme.color(if original.active {
                    theme::PaletteRole::Primary
                } else {
                    theme::PaletteRole::Muted
                }));
                if let Some(body) = note_quad(x, y, right - x, note_height, ends, color.into()) {
                    window.paint_quad(body);
                }
            }
        }
    }

    if let Some(guide) = draw_timing
        && let Some(top) = pitch.note_top(guide.pitch)
    {
        guide.paint(
            bounds,
            beat_start,
            beat_span,
            note_band(top),
            active_theme,
            window,
        );
    }

    if let Some(target) = hovered
        && draw_selected.binary_search(&target.note).is_err()
        && let Some(note) = canvas_scene.note(target.note)
        && let Some((left, right)) = crate::editor::midi_scene::pixel_bounds(note, width)
    {
        let (top, note_height) = note_band(note.y);
        let ends = (note.leading_edge_visible, note.trailing_edge_visible);
        let w = right - left;
        if let Some(outline) = note_quad(left, top, w, note_height, ends, gpui::transparent_black())
        {
            let stroke = px(1.0_f32.min(note_height));
            let handle = px(3.0_f32.min(w));
            window.paint_quad(
                outline
                    .border_widths(Edges {
                        top: stroke,
                        bottom: stroke,
                        left: if target.kind == midi_drag::HitKind::ResizeLeading {
                            handle
                        } else {
                            px(1.0)
                        },
                        right: if target.kind == midi_drag::HitKind::ResizeTrailing {
                            handle
                        } else {
                            px(1.0)
                        },
                    })
                    .border_color(rgb(active_theme.color(theme::PaletteRole::Muted))),
            );
        }
    }
    if let Some((first, last)) = draw_marquee {
        let left = first[0].min(last[0]);
        let top = first[1].min(last[1]);
        let width = (first[0] - last[0]).abs();
        let height = (first[1] - last[1]).abs();
        let marquee_color = active_theme.color(theme::PaletteRole::Primary);
        quad(window, left, top, width.max(1.0), 1.0, marquee_color);
        quad(
            window,
            left,
            top + height,
            width.max(1.0),
            1.0,
            marquee_color,
        );
        quad(window, left, top, 1.0, height.max(1.0), marquee_color);
        quad(
            window,
            left + width,
            top,
            1.0,
            height.max(1.0),
            marquee_color,
        );
    }

    // Held chords are lines, separate from authored/selected note bodies.
    for note in draw_step.into_iter().flatten() {
        let Some((row_top, row_bottom)) = pitch.visible_row(note.pitch) else {
            continue;
        };
        let first = i128::from(note.start.raw()).max(beat_start);
        let last = i128::from(note.start.raw())
            .saturating_add(i128::from(note.duration.raw()))
            .min(beat_start.saturating_add(i128::from(raw_span)));
        if first >= last {
            continue;
        }
        let left = ((first - beat_start) as f64 / raw_span as f64) as f32 * width;
        let right = ((last - beat_start) as f64 / raw_span as f64) as f32 * width;
        let y = (row_top + row_bottom) * 0.5 * height;
        quad(
            window,
            left,
            y - 1.0,
            right - left,
            2.0,
            active_theme.color(theme::PaletteRole::Primary),
        );
    }

    // Draw the insertion position last so sustained notes cannot hide it.
    if let Some(marker) = draw_marker.map(i128::from)
        && marker >= beat_start
        && marker < beat_start.saturating_add(i128::from(raw_span))
    {
        let x = (marker.saturating_sub(beat_start) as f64 / raw_span as f64) as f32 * width;
        quad(
            window,
            x,
            0.0,
            1.0,
            height,
            active_theme.color(theme::PaletteRole::Text),
        );
        let cap_left = (x - 3.0).max(0.0);
        quad(
            window,
            cap_left,
            0.0,
            7.0_f32.min(width - cap_left),
            3.0,
            active_theme.color(theme::PaletteRole::Primary),
        );
    }

    selection_edges.paint(
        bounds,
        active_theme.color(theme::PaletteRole::Primary),
        window,
        "notes",
    );
    let rendered_context = crate::editor::midi_stroke::StrokeContext {
        generation,
        revision,
        clip: clip_id,
        clip_length: clip_len.raw(),
        // The checked playback minimum is captured on gesture
        // admission, never prepared or scanned during painting.
        minimum_gate: 1,
        grid,
        effective_grid: grid,
        grid_origin: 0,
        snap_modifier: false,
        pitch_modifier: false,
        view_start: beat_start,
        view_span: beat_span.raw(),
        pitch,
        bounds: crate::editor::midi_stroke::CanvasBounds {
            x: f32::from(bounds.origin.x),
            y: f32::from(bounds.origin.y),
            width,
            height,
        },
        pitch_locked: draw_pitch_locked,
        draw_mode,
    };
    entity
        .read(cx)
        .renew_midi_draw_pointer(rendered_context, entity.entity_id(), window);
    let authoring_length = BeatTime::from_raw(rendered_context.authoring_length()?);
    Some((rendered_context, authoring_length))
}
