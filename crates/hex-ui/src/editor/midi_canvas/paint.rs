//! Piano-roll grid, note canvas and toolbar paint implementation.
//!
//! Orchestrates piano-roll state gathering across cohesive sibling submodules:
//! - `roll_paint`: note grid, pitch lanes, previews, marquee, and marker painting.
//! - `roll_events`: canvas scroll-wheel, mouse-down, and hover event handlers.
//! - `timing_guide`: how early or late a freely dragged note sits.
//! - `chrome`: clip source-control sidebar and MIDI editor toolbar.
use super::*;

mod chrome;
mod roll_events;
mod roll_paint;
mod timing_guide;

pub(super) struct RollPaintInput {
    ghosts: std::sync::Arc<[hex_project::MidiNoteInsert]>,
    references: Option<std::sync::Arc<[crate::editor::midi_scene::InsertGeometry]>>,
    selection_edges: crate::editor::selection_edges::Edges,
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
    pub(super) draw_timing: Option<timing_guide::TimingGuide>,
    pub(super) draw_stroke: Option<std::sync::Arc<crate::editor::midi_stroke::StrokePreview>>,
    pub(super) draw_creation: Option<(hex_project::MidiNoteInsert, u64)>,
    pub(super) draw_live_recorded: Vec<(hex_project::MidiNoteInsert, bool)>,
    pub(super) draw_marquee: Option<crate::editor::midi_selection::Marquee>,
    pub(super) draw_marker: Option<u64>,
    pub(super) draw_step: [Option<hex_project::MidiNoteInsert>; 128],
    pub(super) draw_time: Option<(u64, u64)>,
    pub(super) draw_pitch_locked: bool,
    pub(super) draw_mode: bool,
    pub(super) steps: bool,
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
        window: &gpui::Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let state = std::sync::Arc::clone(self.state.as_ref()?);
        let clip_id = self.detail_clip_id()?;
        let source = state.project.midi_source(clip_id)?;
        let clip_len = source.source_length();
        let source_values = self
            .midi_header_loop_values(clip_id, state.revision)
            .or_else(|| {
                crate::editor::midi_source_controls::SourceValues::for_clip(&state.project, clip_id)
            })?;
        let owner = (self.project_generation, clip_id);
        let ghosts = match self.midi_editor.ghosts.get(owner, state.revision, source) {
            Ok(notes) => notes,
            Err(error) => {
                self.error = Some(error.0.into());
                Default::default()
            }
        };
        let grid_height = self.piano_grid_height();
        if self.midi_editor.piano_view_clip != Some(owner) {
            let cycle = source_values.active_loop();
            self.midi_editor.pattern = Default::default();
            self.midi_editor.piano_pitch =
                crate::editor::PitchViewport::default_for_height(grid_height);
            self.midi_editor.piano_pitch_note_fit = false;
            self.timeline_nav.zoom_fit.clear_clip();
            self.cancel_midi_note_gesture();
            if !self.midi_editor.time_selection.arranger_range
                || self.midi_time_selection_bounds().is_none()
            {
                self.clear_midi_time_selection();
                self.midi_editor.marker = Some(cycle.map_or(0, |(start, _)| start));
            }
            self.midi_editor.piano_view_clip = Some(owner);
            self.cancel_midi_audition();
            self.midi_editor.step.cancel_pending();
            if self.midi_editor.step.enabled {
                self.reprepare_controller_for_recording();
                self.cancel_computer_keyboard();
            }
            let initial_end = state
                .project
                .midi_clip(clip_id)
                .map_or(clip_len.raw(), |clip| {
                    let loop_end = clip.scope_range().map_or(0, |(_, end)| end.raw());
                    let clip_end = clip.clip_end().map_or(0, BeatTime::raw);
                    clip_len.raw().max(loop_end).max(clip_end)
                });
            self.midi_editor.piano_zoom_wheel_accum = 0.0;
            let (start, end) = cycle.unwrap_or_else(|| {
                (
                    0,
                    crate::editor::midi_scene::fit_span(initial_end, BeatTime::ONE.raw()),
                )
            });
            self.midi_editor.piano_beat_start = i128::from(start);
            self.midi_editor.piano_beat_span = BeatTime::from_raw(end - start);
            // Keep the familiar row scale if it shows material. On first open
            // only, bring an entirely offscreen phrase into the same time view.
            let mut range: Option<(u8, u8)> = None;
            for (_, _, pitch) in source
                .notes()
                .iter()
                .map(|n| (n.start(), n.duration(), n.pitch()))
                .chain(ghosts.iter().map(|n| (n.start, n.duration, n.pitch)))
                .filter(|(at, duration, _)| {
                    at.raw() < end && at.raw().saturating_add(duration.raw()) > start
                })
            {
                if self.midi_editor.piano_pitch.contains(pitch) {
                    range = None;
                    break;
                }
                let (low, high) = range.unwrap_or((pitch, pitch));
                range = Some((low.min(pitch), high.max(pitch)));
            }
            if let Some((low, high)) = range
                && let Some(viewport) = crate::editor::zoom_fit::note_rows(low, high)
            {
                self.midi_editor.piano_pitch = viewport;
                self.midi_editor.piano_pitch_note_fit = true;
            }
            if self.midi_editor.fold.is_some() {
                self.remember_unfolded_rows();
            }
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
        let key_width = self.refresh_drum_keys();
        if source.pattern_mode() && self.pattern_available() {
            return Some(self.pattern_panel(clip_id, source_values, source, cx));
        }
        self.refresh_fold(revision, source, &ghosts);
        let beat_start = self.midi_editor.piano_beat_start;
        let beat_span = self.midi_editor.piano_beat_span;
        let pitch = self.midi_editor.piano_pitch;
        let grid = self.midi_editor.snap_grid;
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
        let references = self.midi_editor.references.visible(&state.project, &scene);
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
        let selected_ids = self
            .velocity_marquee_highlight()
            .unwrap_or_else(|| self.displayed_midi_selection().shared_ids());
        let draw_primary = self.displayed_midi_selection().primary();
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
        let scope = if let Some((first, last)) = self.midi_time_selection_bounds() {
            chrome::Scope::Time { first, last }
        } else if self.midi_editor.selection.len() > 1 {
            chrome::Scope::Notes(self.midi_editor.selection.len())
        } else if let Some((id, (pitch, start, length, velocity))) =
            selected.zip(selected_note_data)
        {
            chrome::Scope::Note {
                id,
                pitch,
                start,
                length,
                velocity,
            }
        } else {
            chrome::Scope::Clip
        };

        let canvas_scene = std::sync::Arc::clone(&scene);
        let draw_selected = selected_ids;
        let draw_previews = self.displayed_midi_single_previews();
        let draw_groups = self.displayed_midi_group_previews();
        let draw_timing = self.midi_timing_guide();
        let draw_stroke = self.displayed_midi_stroke_preview();
        let draw_creation = self.displayed_midi_creation();
        let draw_live_recorded = arrangement
            .and_then(|clip| {
                let preview = self.live_midi_recording_preview_for_clip(clip_id)?;
                Some(preview.piano_notes(
                    clip,
                    state.project.tempo_map(),
                    pitch,
                    beat_start..beat_start + i128::from(beat_span.raw()),
                ))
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
        let hover_allowed = self.interaction.context_menu.is_none()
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
        let active_theme = theme::ActiveTheme::get(cx);
        let mut roll = div()
            .id("midi-note-roll")
            .relative()
            .h_full()
            .flex_1()
            .min_w_0()
            .overflow_hidden()
            .bg(rgb(active_theme.color(theme::PaletteRole::Background)))
            .border_1()
            .border_color(rgb(active_theme.color(theme::PaletteRole::Border)))
            .track_focus(&self.midi_editor.focus)
            .key_context("hex_midi")
            .debug_selector(|| "midi-note-roll".into());
        let entity = cx.entity();
        let canvas_scene_events = std::sync::Arc::clone(&scene);
        let playhead_slots = std::rc::Rc::clone(&self.audio_pub.playback_subviews.slots);
        let playhead_raw_span = beat_span.raw();
        let paint_input = RollPaintInput {
            ghosts,
            references,
            selection_edges: self.note_selection_edges(key, notes),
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
            steps: self.midi_editor.before_steps.is_some(),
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
            .children((pitch.pitches() == 0).then(|| {
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_xs()
                    .debug_selector(|| "no-loaded-pads".into())
                    .child(theme::text("load a pad or turn off fold to show all keys"))
            }))
            .children([self.piano_roll_playhead_element(cx)]);
        let width = self
            .audio_detail
            .detail_resize
            .inspector_width(self.workspace_body_width(window));
        let kind = crate::editor::clip_chrome::Content::Midi;
        let (name, flavor, active) = if let Some(clip) = arrangement {
            (clip.name(), clip.flavor(), clip.active())
        } else {
            let clip = state.project.session_midi_clip(clip_id)?;
            (clip.name(), clip.flavor(), clip.active())
        };
        let owner = state.project.track(self.detail_midi_clip_owner_track()?)?;
        let active = self.displayed_clip_active(clip_id, active);
        let fill = theme::clip_activity_fill(
            active_theme,
            owner.color(),
            self.displayed_clip_flavor(clip_id, flavor),
            false,
            active,
        );
        let title = self
            .clip_editor_title(kind, fill, active, cx)
            .child(div().min_w_0().flex_1().truncate().child(theme::text(name)))
            .children(self.clip_groove_button(clip_id, cx))
            .child(div().flex_shrink_0().child(theme::text("midi")));
        let target = chrome::MidiClipTarget {
            clip_id,
            revision,
            generation,
        };
        let source_column = self.midi_inspector_body(
            target,
            source_values,
            arrangement.is_some(),
            scope,
            width,
            cx,
        );
        let toolbar = self.midi_editor_toolbar(clip_id, arrangement.is_some(), grid, cx);

        let roll_area = div()
            .flex_1()
            .min_h_0()
            .flex()
            .children([self.piano_keys(key_width, cx)])
            .children([roll.children(self.time_selection_cursor_layer())]);
        let source_ruler = self.midi_source_ruler(window, key_width, cx);
        let inspector = self
            .clip_editor_inspector(kind, width, cx)
            .child(title)
            .child(source_column);
        let timeline = div()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .child(toolbar)
            .children([source_ruler])
            .child(roll_area);
        let panel =
            self.clip_editor_frame(kind, self.piano_panel_height(), inspector, timeline, cx);
        let velocity = self.velocity_lane(
            width + crate::editor::clip_detail_resize::DIVIDER + key_width,
            cx,
        );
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
