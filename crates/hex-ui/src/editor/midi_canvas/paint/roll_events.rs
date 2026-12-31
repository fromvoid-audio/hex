//! Piano-roll canvas wheel, mouse-down, and hover event handlers.
use super::*;
use gpui::Pixels;

pub(super) fn register_roll_events(
    input: RollEventInput,
    bounds: Bounds<Pixels>,
    hitbox: gpui::Hitbox,
    rendered_context: crate::editor::midi_stroke::StrokeContext,
    authoring_length: BeatTime,
    window: &mut Window,
) {
    let RollEventInput {
        entity,
        clip_id,
        clip_len,
        revision,
        generation,
        beat_start,
        beat_span,
        pitch,
        grid,
        canvas_scene_events,
        hover_allowed,
    } = input;
    let width = f32::from(bounds.size.width);
    let height = f32::from(bounds.size.height);
    let Some(row_height) = pitch.row_height_pixels(height) else {
        return;
    };
    let wheel_entity = entity.clone();
    window.on_mouse_event(move |event: &ScrollWheelEvent, phase, _, cx| {
        if !phase.capture()
            || !bounds.contains(&event.position)
            || wheel_entity.read(cx).has_blocking_overlay()
        {
            return;
        }
        let Some(nav) = crate::editor::midi_wheel::resolve(
            event.modifiers,
            event.delta,
            event.physical_delta(),
        ) else {
            return;
        };
        cx.stop_propagation();
        wheel_entity.update(cx, |view, cx| {
            let canvas = gesture_bounds_from(bounds);
            let changed = match nav {
                crate::editor::midi_wheel::WheelNav::Scroll { pitch, time } => {
                    view.scroll_piano_wheel(canvas, pitch, time)
                }
                crate::editor::midi_wheel::WheelNav::ZoomTime(delta) => {
                    view.zoom_piano_wheel_at(canvas, f32::from(event.position.x), delta)
                }
                crate::editor::midi_wheel::WheelNav::ZoomPitch(delta) => {
                    view.zoom_piano_pitch_wheel_at(canvas, f32::from(event.position.y), delta)
                }
            };
            if changed {
                cx.notify();
            }
        });
    });
    let mouse_down_entity = entity.clone();
    let event_scene = std::sync::Arc::clone(&canvas_scene_events);
    window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
        if !phase.bubble()
            || !matches!(event.button, MouseButton::Left | MouseButton::Middle)
            || !bounds.contains(&event.position)
        {
            return;
        }
        let width = f32::from(bounds.size.width);
        let height = f32::from(bounds.size.height);
        let x = f32::from(event.position.x - bounds.origin.x);
        let y = f32::from(event.position.y - bounds.origin.y);
        let effective_grid = midi_drag::effective_grid(grid, event.modifiers.secondary());
        let gesture_bounds = [
            f32::from(bounds.origin.x),
            f32::from(bounds.origin.y),
            width,
            height,
        ];
        mouse_down_entity.update(cx, |view, view_cx| {
            if view.has_blocking_overlay() {
                return;
            }
            if view.midi_editor.ruler.cancel() {
                view_cx.notify();
            }
            if view.project_generation == generation
                && view.state.as_ref().is_some_and(|s| s.revision == revision)
                && view.detail_clip_id() == Some(clip_id)
                && (event.button == MouseButton::Middle
                    || (view.midi_editor.pan.enabled && !view.interaction.time_selection_key_held))
            {
                view.midi_editor.focus.focus(window);
                if view.begin_piano_pan(
                    rendered_context.bounds,
                    [f32::from(event.position.x), f32::from(event.position.y)],
                    event.button,
                    window,
                    view_cx,
                ) {
                    view_cx.notify();
                }
                return;
            }
            if event.button != MouseButton::Left {
                return;
            }
            let Some(current_revision) = view
                .state
                .as_ref()
                .filter(|s| s.project.midi_source(clip_id).is_some())
                .map(|s| s.revision)
            else {
                return;
            };
            if view.project_generation != generation
                || view.detail_clip_id() != Some(clip_id)
                || view.midi_canvas_edit_blocked()
            {
                return;
            }
            let mut rendered_context = rendered_context;
            rendered_context.revision = current_revision;
            view.cancel_all_midi_marquees();
            view.midi_editor.focus.focus(window);
            let mut hit_cycle = view.midi_editor.hit_cycle;
            // Check pending moved note previews first so clicking a
            // note immediately after moving it (single or group) hits
            // its displayed preview rather than its stale canonical position.
            let pending_hit = view
                .displayed_midi_single_previews()
                .into_iter()
                .rev()
                .find_map(|(id, preview, prefix)| {
                    let geom = event_scene.rebased_preview_geometry(id, preview, prefix)?;
                    let (left, right) = crate::editor::midi_scene::pixel_bounds(geom, width)?;
                    let top = geom.y * height;
                    let bottom = top + row_height;
                    (x >= left && x <= right && y >= top && y <= bottom).then_some(geom)
                })
                .or_else(|| {
                    view.displayed_midi_group_previews()
                        .into_iter()
                        .rev()
                        .filter(|(_, group)| !group.is_copy())
                        .find_map(|(originals, group)| {
                            let prefix = group.source_prefix();
                            originals.iter().find_map(|orig| {
                                let preview = group.preview(orig.id)?;
                                let geom = event_scene.rebased_preview_geometry(
                                    orig.id,
                                    NotePreview {
                                        start: preview.start,
                                        duration: preview.duration,
                                        pitch: preview.pitch,
                                    },
                                    prefix,
                                )?;
                                let (left, right) =
                                    crate::editor::midi_scene::pixel_bounds(geom, width)?;
                                let top = geom.y * height;
                                let bottom = top + row_height;
                                (x >= left && x <= right && y >= top && y <= bottom).then_some(geom)
                            })
                        })
                });
            let hit = pending_hit.or_else(|| {
                event_scene
                    .hit(x, y, width, height, &mut hit_cycle)
                    .and_then(|id| {
                        if view.displayed_midi_note_override(clip_id, id).is_some() {
                            return None;
                        }
                        event_scene.note(id)
                    })
            });
            if view.interaction.time_selection_key_held
                || (hit.is_none()
                    && !view.midi_editor.draw_mode
                    && event.click_count < 2
                    && !event.modifiers.secondary())
            {
                view.cancel_midi_audition();
                if view.begin_midi_grid_time_selection(
                    rendered_context.bounds,
                    f32::from(event.position.x),
                    event.modifiers.secondary(),
                    window,
                    view_cx,
                ) {
                    view_cx.stop_propagation();
                    view_cx.notify();
                }
                return;
            }
            let step_select = view.midi_editor.before_steps.is_some() && event.modifiers.shift;
            if view.midi_editor.draw_mode && !step_select {
                // Step strokes always use their displayed division and pitch.
                // Free movement and copying belong to the Edit tool.
                if view.midi_editor.before_steps.is_some()
                    && (event.modifiers.secondary() || event.modifiers.alt)
                {
                    return;
                }
                view.clear_midi_time_selection();
                if event.click_count != 1 {
                    return;
                }
                view.midi_editor.hit_cycle = hit_cycle;
                if view.begin_midi_draw(
                    rendered_context,
                    [f32::from(event.position.x), f32::from(event.position.y)],
                    hit.map(|note| note.id),
                    StrokeModifiers::from_platform(event.modifiers),
                    window,
                    view_cx,
                ) {
                    view_cx.stop_propagation();
                    view_cx.notify();
                }
                return;
            }
            if let Some(note) = hit {
                view.clear_midi_time_selection();
                view.midi_editor.time_selection.cancel();
                view.midi_editor.hit_cycle = hit_cycle;
                if event.click_count >= 2 {
                    view.midi_editor.note_gesture = None;
                    view.midi_editor.group_gesture = None;
                    view.midi_editor.selection.set_single(note.id);
                    view.enqueue(Request::Edit(Command::from(
                        hex_project::MidiCommand::RemoveMidiNote(note.id),
                    )));
                    view_cx.notify();
                    return;
                }
                if event.modifiers.shift {
                    let changed = view.midi_editor.selection.toggle(note.id).unwrap_or(false);
                    view.audition_midi_selection();
                    if changed {
                        view.midi_editor.note_gesture = None;
                        view.midi_editor.group_gesture = None;
                    }
                    view_cx.notify();
                    return;
                }
                let was_selected = view.midi_editor.selection.contains(note.id);
                if !was_selected {
                    view.midi_editor.selection.set_single(note.id);
                    view.midi_editor.note_gesture = None;
                    view.midi_editor.group_gesture = None;
                }
                view.audition_midi_selection();
                let Some((left, right)) = crate::editor::midi_scene::pixel_bounds(note, width)
                else {
                    return;
                };
                let note_width = right - left;
                let kind = midi_drag::selected_hit_kind(
                    x,
                    left,
                    note_width,
                    note.leading_edge_visible,
                    note.trailing_edge_visible,
                    was_selected,
                );
                if view.midi_editor.selection.len() > 1 || event.modifiers.alt {
                    let Some(project_clip) = view
                        .state
                        .as_ref()
                        .and_then(|state| state.project.midi_source(clip_id))
                    else {
                        return;
                    };
                    let mut originals = Vec::new();
                    if originals
                        .try_reserve_exact(view.midi_editor.selection.len())
                        .is_err()
                    {
                        view.error = Some("could not reserve selected midi notes".into());
                        return;
                    }
                    for selected_note in project_clip.notes() {
                        if !view.midi_editor.selection.contains(selected_note.id()) {
                            continue;
                        }
                        let (start, duration, pitch) = view
                            .displayed_midi_note_override(clip_id, selected_note.id())
                            .filter(|(_, prefix)| *prefix == 0)
                            .map_or(
                                (
                                    selected_note.start().raw(),
                                    selected_note.duration().raw(),
                                    selected_note.pitch(),
                                ),
                                |(preview, _)| (preview.start, preview.duration, preview.pitch),
                            );
                        originals.push(crate::editor::midi_group_drag::GroupNote {
                            id: selected_note.id(),
                            active: selected_note.active(),
                            start,
                            duration,
                            pitch,
                            channel: selected_note.channel(),
                            velocity: selected_note.velocity(),
                        });
                    }
                    if originals.len() != view.midi_editor.selection.len() {
                        view.midi_editor.group_gesture = None;
                        return;
                    }
                    let effective_clip_len = originals.iter().fold(clip_len.raw(), |len, note| {
                        len.max(note.start.saturating_add(note.duration))
                    });
                    view.midi_editor.note_gesture = None;
                    let gesture = crate::editor::midi_group_drag::GroupGesture::begin(
                        crate::editor::midi_group_drag::GroupStart {
                            copy: event.modifiers.alt,
                            kind,
                            generation,
                            revision: current_revision,
                            clip: clip_id,
                            selection_epoch: view.midi_editor.selection.epoch(),
                            originals,
                            pointer: [f32::from(event.position.x), f32::from(event.position.y)],
                            bounds: gesture_bounds,
                            beat_start,
                            beat_span: beat_span.raw(),
                            pitch,
                            clip_length: effective_clip_len,
                            grid,
                            grid_origin: 0,
                        },
                    );
                    if let Some(gesture) = gesture
                        && view.capture_midi_note_pointer(
                            rendered_context,
                            note.id,
                            gesture.kind(),
                            gesture.is_copy(),
                            window,
                            view_cx,
                        )
                    {
                        view.midi_editor.group_gesture = Some(gesture);
                        view_cx.stop_propagation();
                    }
                    view_cx.notify();
                    return;
                }
                let (start, duration, note_pitch) = view
                    .displayed_midi_note_override(clip_id, note.id)
                    .filter(|(_, prefix)| *prefix == 0)
                    .map_or((note.start, note.duration, note.pitch), |(preview, _)| {
                        (preview.start, preview.duration, preview.pitch)
                    });
                let effective_clip_len = clip_len.raw().max(start.saturating_add(duration));
                let gesture = Some(midi_drag::GestureStart {
                    generation,
                    revision: current_revision,
                    clip: clip_id,
                    note: note.id,
                    active: note.active,
                    original: NotePreview {
                        start,
                        duration,
                        pitch: note_pitch,
                    },
                    channel: note.channel,
                    velocity: note.velocity,
                    kind,
                    pointer: [f32::from(event.position.x), f32::from(event.position.y)],
                    bounds: gesture_bounds,
                    beat_start,
                    beat_span: beat_span.raw(),
                    clip_length: effective_clip_len,
                    pitch,
                    grid,
                    grid_origin: 0,
                })
                .and_then(midi_drag::begin);
                if let Some(gesture) = gesture
                    && view.capture_midi_note_pointer(
                        rendered_context,
                        note.id,
                        kind,
                        false,
                        window,
                        view_cx,
                    )
                {
                    view.midi_editor.note_gesture = Some(gesture);
                    view_cx.stop_propagation();
                }
                view_cx.notify();
                return;
            }
            view.midi_editor.note_gesture = None;
            view.midi_editor.group_gesture = None;
            view.midi_editor.hit_cycle = None;
            if !view.midi_editor.draw_mode && event.click_count < 2 {
                let Some(local_beat) = beat_at_x(
                    x,
                    width,
                    beat_start,
                    beat_span,
                    authoring_length,
                    effective_grid,
                ) else {
                    return;
                };
                view.cancel_midi_audition();
                view.clear_midi_time_selection();
                view.midi_editor.time_selection.cancel();
                view.midi_editor.marker = Some(local_beat.raw());
                if let Some(marquee) =
                    view.midi_marquee_context(rendered_context.bounds)
                        .and_then(|context| {
                            crate::editor::midi_selection::Marquee::begin(
                                context,
                                [x, y],
                                event.modifiers.shift,
                                &view.midi_editor.selection,
                            )
                        })
                    && view.capture_midi_marquee_pointer(
                        &marquee,
                        crate::editor::midi_marquee::Surface::Piano(std::sync::Arc::clone(
                            &event_scene,
                        )),
                        window,
                        view_cx,
                    )
                {
                    view.midi_editor.marquee = Some(marquee);
                    view_cx.stop_propagation();
                }
                view_cx.notify();
                return;
            }
            if view.midi_editor.draw_mode && event.click_count > 1 {
                return;
            }
            let Some(prefix) = rendered_context.authoring_prefix() else {
                return;
            };
            let authoring_length = BeatTime::from_raw(authoring_length.raw() + prefix);
            let Some(local_beat) = beat_at_x(
                x,
                width,
                beat_start + i128::from(prefix),
                beat_span,
                authoring_length,
                effective_grid,
            ) else {
                return;
            };
            let Some(pitch) = pitch.pitch_at_y(y, height) else {
                return;
            };
            let local = local_beat.raw();
            let duration =
                midi_drag::default_gate_raw(u64::MAX.saturating_sub(local), effective_grid);
            if local >= authoring_length.raw() || duration == 0 {
                return;
            }
            view.clear_midi_time_selection();
            view.midi_editor.time_selection.cancel();
            view.cancel_all_midi_marquees();
            if view.begin_midi_creation(
                rendered_context,
                f32::from(event.position.x),
                hex_project::MidiNoteInsert {
                    active: true,
                    start: local_beat,
                    duration: BeatTime::from_raw(duration),
                    pitch,
                    channel: 0,
                    velocity: 100,
                },
                StrokeModifiers::from_platform(event.modifiers),
                window,
                view_cx,
            ) {
                view_cx.stop_propagation();
            }
            view_cx.notify();
        });
    });
    let mouse_move_entity = entity.clone();
    let hover_scene = std::sync::Arc::clone(&canvas_scene_events);
    window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
        // GPUI's dragging() recognizes only the left button.
        if matches!(
            event.pressed_button,
            Some(MouseButton::Left | MouseButton::Middle)
        ) || !phase.capture()
        {
            return;
        }
        mouse_move_entity.update(cx, |view, view_cx| {
            let target = if hover_allowed
                && hitbox.is_hovered(window)
                && view.project_generation == generation
                && view.state.as_ref().is_some_and(|s| s.revision == revision)
                && view.detail_clip_id() == Some(clip_id)
                && !view.midi_canvas_edit_blocked()
            {
                hover_scene.hover(
                    f32::from(event.position.x - bounds.origin.x),
                    f32::from(event.position.y - bounds.origin.y),
                    width,
                    height,
                    view.midi_editor.hit_cycle,
                    view.midi_editor.selection.ids(),
                )
            } else {
                None
            };
            if view.midi_editor.hover != target {
                view.midi_editor.hover = target;
                view_cx.notify();
            }
        });
    });
}
