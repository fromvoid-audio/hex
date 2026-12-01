//! Piano-roll grid, note canvas and toolbar paint implementation.
//!
//! Orchestrates piano-roll state gathering across cohesive sibling submodules:
//! - `roll_paint`: note grid, pitch lanes, previews, marquee, and marker painting.
//! - `roll_events`: canvas scroll-wheel, mouse-down, and hover event handlers.
//! - `chrome`: clip source-control sidebar and MIDI editor toolbar.
use super::*;

mod chrome;
mod roll_events;
mod roll_paint;

pub(super) struct RollPaintInput {
    pub(super) entity: gpui::Entity<EditorView>,
    pub(super) clip_id: hex_project::ClipId,
    pub(super) clip_len: BeatTime,
    pub(super) revision: u64,
    pub(super) generation: u64,
    pub(super) selection_epoch: u64,
    pub(super) beat_start: i128,
    pub(super) beat_span: BeatTime,
    pub(super) pitch: crate::editor::PitchViewport,
    pub(super) grid: crate::editor::midi_drag::MidiGrid,
    pub(super) grid_origin: u64,
    pub(super) canonical_grid_origin: u64,
    pub(super) canvas_scene: std::sync::Arc<crate::editor::midi_scene::MidiScene>,
    pub(super) draw_overwrite: Option<hex_project::MidiNoteOverwriteGeometry>,
    pub(super) draw_selected: std::sync::Arc<[hex_project::NoteId]>,
    pub(super) draw_primary: Option<hex_project::NoteId>,
    pub(super) draw_previews: Vec<(
        hex_project::NoteId,
        crate::editor::midi_drag::NotePreview,
        u64,
    )>,
    pub(super) draw_groups: Vec<(
        std::sync::Arc<[crate::editor::midi_group_drag::GroupNote]>,
        crate::editor::midi_group_drag::GroupGesture,
    )>,
    pub(super) draw_stroke: Option<std::sync::Arc<crate::editor::midi_stroke::StrokePreview>>,
    pub(super) draw_creation: Option<hex_project::MidiNoteInsert>,
    pub(super) draw_live_recorded: Vec<(hex_project::MidiNoteInsert, bool)>,
    pub(super) draw_marquee: Option<crate::editor::midi_selection::Marquee>,
    pub(super) draw_marker: Option<u64>,
    pub(super) draw_step: [Option<hex_project::MidiNoteInsert>; 128],
    pub(super) draw_time: Option<(u64, u64)>,
    pub(super) draw_pitch_locked: bool,
    pub(super) draw_mode: bool,
    pub(super) draw_hit_cycle: Option<crate::editor::midi_scene::HitCycle>,
    pub(super) drag_cursor: Option<gpui::CursorStyle>,
    pub(super) hover_allowed: bool,
}

pub(super) struct RollEventInput {
    pub(super) entity: gpui::Entity<EditorView>,
    pub(super) clip_id: hex_project::ClipId,
    pub(super) clip_len: BeatTime,
    pub(super) revision: u64,
    pub(super) generation: u64,
    pub(super) beat_start: i128,
    pub(super) beat_span: BeatTime,
    pub(super) pitch: crate::editor::PitchViewport,
    pub(super) grid: crate::editor::midi_drag::MidiGrid,
    pub(super) canonical_grid_origin: u64,
    pub(super) canvas_scene_events: std::sync::Arc<crate::editor::midi_scene::MidiScene>,
    pub(super) hover_allowed: bool,
}

impl EditorView {
    pub(super) fn piano_panel_height(&self) -> f32 {
        (self.audio_detail.detail_body_height - self.midi_editor.velocity.visible_height())
            .max(64.0)
    }

    /// Same resolved geometry the editor hands to the note grid and key gutter.
    pub(in crate::editor) fn piano_grid_height(&self) -> f32 {
        (self.piano_panel_height()
            - MIDI_TOOLBAR_HEIGHT
            - crate::editor::timeline_strip::RULER_HEIGHT
            - crate::editor::timeline_strip::LOOP_HEIGHT
            - PANEL_TOP_BORDER
            - 2.0 * NOTE_GRID_BORDER)
            .max(0.0)
    }

    pub(in crate::editor) fn midi_editor(
        &mut self,
        _window: &gpui::Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let state = std::sync::Arc::clone(self.state.as_ref()?);
        let clip_id = self.detail_clip_id()?;
        let source = state.project.midi_source(clip_id)?;
        let clip_len = source.source_length();
        let owner = (self.project_generation, clip_id);
        let grid_height = self.piano_grid_height();
        if self.midi_editor.piano_view_clip != Some(owner) {
            self.midi_editor.piano_pitch =
                crate::editor::PitchViewport::default_for_height(grid_height);
            self.midi_editor.piano_pitch_note_fit = false;
            self.zoom_fit.clear_clip();
            self.cancel_midi_note_gesture();
            self.clear_midi_time_selection();
            self.midi_editor.piano_view_clip = Some(owner);
            self.midi_editor.marker = Some(BeatTime::ZERO.raw());
            self.cancel_midi_audition();
            self.midi_editor.step.cancel_pending();
            if self.midi_editor.step.enabled {
                self.reprepare_controller_for_recording();
                self.cancel_computer_keyboard();
            }
            let initial_end = state
                .project
                .midi_clip(clip_id)
                .and_then(hex_project::MidiClip::scope_range)
                .map_or(clip_len.raw(), |(_, end)| end.raw().max(clip_len.raw()));
            self.midi_editor.piano_zoom_wheel_accum = 0.0;
            self.midi_editor.piano_beat_start = 0;
            self.midi_editor.piano_beat_span = BeatTime::from_raw(
                crate::editor::midi_scene::fit_span(initial_end, BeatTime::ONE.raw()),
            );
        } else if self.midi_editor.piano_pitch_grid_height != grid_height
            && !self.midi_editor.piano_pitch_note_fit
        {
            let constrained = self
                .midi_editor
                .piano_pitch
                .constrain_to_height(grid_height);
            if constrained != self.midi_editor.piano_pitch {
                self.cancel_midi_note_gesture();
                self.midi_editor.piano_pitch = constrained;
            }
        }
        self.midi_editor.piano_pitch_grid_height = grid_height;

        let arrangement = state.project.midi_clip(clip_id);
        let revision = state.revision;
        let generation = self.project_generation;
        let source_values = self
            .midi_header_loop_values(clip_id, revision)
            .or_else(|| {
                crate::editor::midi_source_controls::SourceValues::for_clip(&state.project, clip_id)
            })?;
        let beat_start = self.midi_editor.piano_beat_start;
        let beat_span = self.midi_editor.piano_beat_span;
        let pitch = self.midi_editor.piano_pitch;
        let grid = self.midi_editor.snap_grid;
        let grid_origin = self
            .midi_display_play_start()
            .unwrap_or(source_values.source_start);
        let canonical_grid_origin = source_values.source_start;
        let notes = source.notes();
        let key = crate::editor::midi_scene::SceneKey {
            generation,
            revision,
            clip: clip_id,
            beat_start,
            beat_span: beat_span.raw(),
            pitch,
        };
        let scene = self.midi_editor.scene_cache.get_or_build(key, notes).0;
        let draw_overwrite = match self.midi_overwrite_preview() {
            Ok(preview) => preview,
            Err(error) => {
                self.error = Some(error.to_string().into());
                self.cancel_midi_note_gesture();
                self.retire_pending_midi_drag();
                None
            }
        };
        let selected = if self.midi_editor.selection.len() == 1 {
            self.midi_editor.selection.primary()
        } else {
            None
        };
        let group_selected = self.midi_editor.selection.len() > 1;
        let selected_ids = self
            .velocity_marquee_highlight()
            .unwrap_or_else(|| self.midi_editor.selection.shared_ids());
        let draw_primary = self.midi_editor.selection.primary();
        let selection_epoch = self.midi_editor.selection.epoch();
        let displayed_note = self.displayed_midi_note_gesture();
        let selected_note_data = selected.and_then(|id| {
            if let Some(gesture) = displayed_note.filter(|gesture| gesture.note == id) {
                return Some((
                    gesture.preview.pitch,
                    i128::from(gesture.preview.start) - i128::from(gesture.source_prefix),
                    gesture.preview.duration,
                    gesture.velocity,
                ));
            }
            if let Some(note) = scene.note(id) {
                return Some((
                    note.pitch,
                    i128::from(note.start),
                    note.duration,
                    note.velocity,
                ));
            }
            notes.iter().find(|note| note.id() == id).map(|note| {
                (
                    note.pitch(),
                    i128::from(note.start().raw()),
                    note.duration().raw(),
                    note.velocity(),
                )
            })
        });
        let status = if let Some((first, last)) = self.midi_time_selection_bounds() {
            format!(
                "time {}–{}b · cmd+d duplicate",
                beat_label(first),
                beat_label(last)
            )
        } else if self.midi_editor.selection.len() > 1 {
            format!(
                "{} notes selected · drag to move · option-drag/cmd+d copy · backspace to delete · cmd+a select all",
                self.midi_editor.selection.len()
            )
        } else {
            selected_note_data.map_or_else(
                || {
                    format!(
                        "{} beats · drag: time · shift-drag: notes · double-click: add",
                        beat_label(beat_span.raw())
                    )
                },
                |(pitch, start, duration, velocity)| {
                    format!(
                        "p{pitch} · t{} · g{} · v{}",
                        beat_label(start),
                        beat_label(duration),
                        velocity
                    )
                },
            )
        };

        let canvas_scene = std::sync::Arc::clone(&scene);
        let draw_selected = selected_ids;
        let draw_previews = self.displayed_midi_single_previews();
        let draw_groups = self.displayed_midi_group_previews();
        let draw_stroke = self.displayed_midi_stroke_preview();
        let draw_creation = self.displayed_midi_creation();
        let draw_live_recorded: Vec<(hex_project::MidiNoteInsert, bool)> = arrangement
            .and_then(|clip_ref| {
                let preview = self.live_midi_recording_preview()?;
                (preview.clip == Some(clip_id)).then_some((clip_ref, preview))
            })
            .map(|(clip_ref, preview)| {
                let tempo = state.project.tempo_map();
                let clip_start_raw = i128::from(clip_ref.start().raw());
                preview
                    .notes
                    .into_iter()
                    .filter_map(|(n_start, n_end, pitch, held)| {
                        let start_beat = tempo.frame_to_beat(n_start).ok()?;
                        let end_beat = tempo.frame_to_beat(n_end).ok()?;
                        let rel_start = i128::from(start_beat.raw()).checked_sub(clip_start_raw)?;
                        let rel_end = i128::from(end_beat.raw()).checked_sub(clip_start_raw)?;
                        if rel_start < 0 || rel_end <= rel_start {
                            return None;
                        }
                        let start = BeatTime::from_raw(u64::try_from(rel_start).ok()?);
                        let duration =
                            BeatTime::from_raw(u64::try_from(rel_end - rel_start).ok()?.max(1));
                        Some((
                            hex_project::MidiNoteInsert {
                                active: true,
                                start,
                                duration,
                                pitch,
                                channel: 0,
                                velocity: 100,
                            },
                            held,
                        ))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let draw_marquee = self.midi_editor.marquee.clone();
        let draw_marker = self.midi_editor.marker;
        let draw_step = self.midi_step_preview();
        let draw_time = self.midi_time_selection_bounds();
        let draw_pitch_locked = self.midi_editor.draw_pitch_locked;
        let draw_mode = self.midi_editor.draw_mode;
        let draw_hit_cycle = self.midi_editor.hit_cycle;
        let drag_cursor = if self.midi_editor.pan.gesture.is_some() {
            Some(gpui::CursorStyle::ClosedHand)
        } else if self.midi_editor.pan.enabled {
            Some(gpui::CursorStyle::OpenHand)
        } else {
            None
        }
        .or_else(|| {
            self.midi_editor
                .note_gesture
                .map(|gesture| match gesture.kind {
                    midi_drag::GestureKind::Move { .. } => gpui::CursorStyle::ClosedHand,
                    midi_drag::GestureKind::ResizeLeading { .. } => gpui::CursorStyle::ResizeLeft,
                    midi_drag::GestureKind::ResizeTrailing { .. } => gpui::CursorStyle::ResizeRight,
                })
                .or_else(|| {
                    self.midi_editor
                        .group_gesture
                        .as_ref()
                        .map(|gesture| match gesture.kind() {
                            midi_drag::HitKind::Move => {
                                if gesture.is_copy() {
                                    gpui::CursorStyle::DragCopy
                                } else {
                                    gpui::CursorStyle::ClosedHand
                                }
                            }
                            midi_drag::HitKind::ResizeLeading => gpui::CursorStyle::ResizeLeft,
                            midi_drag::HitKind::ResizeTrailing => gpui::CursorStyle::ResizeRight,
                        })
                })
                .or_else(|| {
                    self.midi_editor
                        .stroke
                        .as_ref()
                        .map(|_| gpui::CursorStyle::Crosshair)
                })
        });
        let hover_allowed = self.context_menu.is_none()
            && !self.midi_canvas_edit_blocked()
            && draw_previews.is_empty()
            && draw_groups.is_empty()
            && draw_stroke.is_none()
            && draw_creation.is_none()
            && draw_marquee.is_none()
            && !self.velocity_marquee_active()
            && self.midi_editor.time_selection.gesture.is_none()
            && self.midi_editor.piano_pitch_zoom.is_none()
            && !self.midi_editor.pan.enabled
            && self.midi_editor.pan.gesture.is_none();
        let mut roll = div()
            .id("midi-note-roll")
            .relative()
            .h_full()
            .flex_1()
            .min_w_0()
            .overflow_hidden()
            .bg(rgb(theme::color(theme::PaletteRole::Background)))
            .border_1()
            .border_color(rgb(theme::color(theme::PaletteRole::Border)))
            .track_focus(&self.midi_editor.focus)
            .key_context("hex_midi")
            .debug_selector(|| "midi-note-roll".into());
        let entity = cx.entity();
        let canvas_scene_events = std::sync::Arc::clone(&scene);
        let playhead_slots = std::rc::Rc::clone(&self.playback_subviews.slots);
        let playhead_raw_span = beat_span.raw();
        let paint_input = RollPaintInput {
            entity: entity.clone(),
            clip_id,
            clip_len,
            revision,
            generation,
            selection_epoch,
            beat_start,
            beat_span,
            pitch,
            grid,
            grid_origin,
            canonical_grid_origin,
            canvas_scene,
            draw_overwrite,
            draw_selected,
            draw_primary,
            draw_previews,
            draw_groups,
            draw_stroke,
            draw_creation,
            draw_live_recorded,
            draw_marquee,
            draw_marker,
            draw_step,
            draw_time,
            draw_pitch_locked,
            draw_mode,
            draw_hit_cycle,
            drag_cursor,
            hover_allowed,
        };
        let event_input = RollEventInput {
            entity,
            clip_id,
            clip_len,
            revision,
            generation,
            beat_start,
            beat_span,
            pitch,
            grid,
            canonical_grid_origin,
            canvas_scene_events,
            hover_allowed,
        };
        roll = roll
            .children([canvas(
                move |bounds, window, _| {
                    if let Ok(mut slots) = playhead_slots.try_borrow_mut() {
                        slots.piano_roll_playhead =
                            Some(crate::editor::playback_subviews::PianoRollPlayheadSlot {
                                bounds,
                                beat_start,
                                raw_span: playhead_raw_span,
                                clip_mask: window.content_mask().bounds,
                            });
                    }
                    window.insert_hitbox(bounds, gpui::HitboxBehavior::Normal)
                },
                move |bounds, hitbox, window, cx| {
                    let Some((rendered_context, authoring_length)) =
                        roll_paint::paint_roll_content(paint_input, bounds, &hitbox, window, cx)
                    else {
                        return;
                    };
                    roll_events::register_roll_events(
                        event_input,
                        bounds,
                        hitbox,
                        rendered_context,
                        authoring_length,
                        window,
                    );
                },
            )
            .absolute()
            .inset_0()])
            .children([self.piano_roll_playhead_element(cx)]);
        let mut panel = div()
            .h(px(self.piano_panel_height()))
            .flex_shrink_0()
            .flex()
            .flex_row()
            .bg(rgb(theme::color(theme::PaletteRole::Surface)))
            .border_t_1()
            .border_color(rgb(theme::color(theme::PaletteRole::Border)));
        let source_column = self.midi_source_column(
            clip_id,
            revision,
            generation,
            source_values,
            arrangement.is_some(),
            cx,
        );
        let toolbar = self.midi_editor_toolbar(
            clip_id,
            revision,
            generation,
            selection_epoch,
            grid,
            selected,
            group_selected,
            status,
            cx,
        );
        let roll_area = div()
            .flex_1()
            .min_h_0()
            .flex()
            .children([self.piano_keys(cx)])
            .children([roll.children(self.time_selection_cursor_layer())]);
        let source_ruler = self.midi_source_ruler(cx);
        panel = panel.child(source_column).child(
            div()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .flex()
                .flex_col()
                .child(toolbar)
                .children([source_ruler])
                .child(roll_area),
        );
        let velocity = self.velocity_lane(cx);
        Some(
            div()
                .flex()
                .flex_col()
                .flex_shrink_0()
                .child(panel)
                .children(velocity),
        )
    }
}
