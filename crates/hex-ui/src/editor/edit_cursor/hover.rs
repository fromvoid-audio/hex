//! Snapped hover cursor preview state and rendering for Arrangement ruler and locator strip.
//! Pure view state: never mutates project state, transport, or committed selections.

use crate::editor::{EditorMode, EditorView, viewport::Viewport};
use crate::theme;
use gpui::{Bounds, Div, Pixels, Point, div, prelude::*, px, relative, rgb};
use hex_widgets::{
    TIME_POSITION_MARKER_HEIGHT, TimeMarkerEdge, TimeMarkerEndpoint, time_position_marker,
};

const HOVER_PREVIEW_OPACITY: f32 = 0.45;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::editor) enum TimelineHoverSurface {
    Ruler,
    BottomRuler,
    LocatorStrip,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::editor) struct TimelineCursorHover {
    pub(in crate::editor) surface: TimelineHoverSurface,
    pub(in crate::editor) generation: u64,
    pub(in crate::editor) revision: u64,
    pub(in crate::editor) viewport: Viewport,
    pub(in crate::editor) frame: u64,
    pointer_x: f32,
    timeline_left: f32,
    timeline_width: f32,
}

fn snapped_timeline_frame_in_project(
    project: &hex_project::Project,
    snap_grid: crate::editor::musical_time::SnapGrid,
    pointer_x: f32,
    timeline_left: f32,
    timeline_width: f32,
    viewport: Viewport,
    free: bool,
) -> Option<u64> {
    let viewport_end = viewport.end()?;
    let candidate =
        crate::editor::seek::pointer_to_frame(pointer_x, timeline_left, timeline_width, viewport)?;
    let snapped = snap_grid.with_platform_modifier(free).snap_frame(
        project,
        candidate,
        viewport,
        timeline_width,
    )?;
    Some(snapped.clamp(viewport.start, viewport_end))
}

impl EditorView {
    /// Resolve a horizontal pointer coordinate inside `bounds` (or its leading buffer)
    /// to a snapped Arrangement frame clamped to the visible viewport.
    pub(in crate::editor) fn snapped_timeline_frame(
        &self,
        pointer_x: f32,
        bounds: Bounds<Pixels>,
        viewport: Viewport,
        free: bool,
    ) -> Option<u64> {
        let state = self.state.as_ref()?;
        snapped_timeline_frame_in_project(
            &state.project,
            self.timeline_nav.snap_grid,
            pointer_x,
            f32::from(bounds.origin.x),
            f32::from(bounds.size.width),
            viewport,
            free,
        )
    }

    fn timeline_cursor_hover_allowed(&self) -> bool {
        self.mode == EditorMode::Arrangement
            && !self.has_blocking_overlay()
            && !self.persistence.opening_project
            && !self.persistence.close_prompt_open
            && !self.persistence.save_dialog_open
            && !self.persistence.export_dialog_open
            && !self.device_panel.preset_dialog_open
            && !self.scrub_active()
            && !self.locked_play_start_drag_active()
            && self.interaction.time_selection_gesture.is_none()
            && self.interaction.time_range_move_gesture.is_none()
            && self.interaction.loop_rail_gesture.is_none()
            && self.interaction.arrangement_pan.is_none()
            && self.interaction.active_clip_drag.is_none()
            && self.browser.active_audio_drag.is_none()
            && self.device_panel.active_native_drag.is_none()
            && self.interaction.active_trim_drag.is_none()
            && self.midi_editor.active_trim_drag.is_none()
            && self.interaction.active_fade_drag.is_none()
            && self.interaction.clip_paint_gesture.is_none()
            && !self.timeline_nav.sections.held()
            && !self.timeline_nav.locators.is_dragging()
            && !self.timeline_nav.locators.naming()
            && !self.track_resize_active()
            && !self.track_reorder_active()
    }

    pub(in crate::editor) fn update_timeline_cursor_hover(
        &mut self,
        surface: TimelineHoverSurface,
        position: Point<Pixels>,
        bounds: Bounds<Pixels>,
        free: bool,
    ) -> bool {
        if !self.timeline_cursor_hover_allowed()
            || !f32::from(position.x).is_finite()
            || !f32::from(position.y).is_finite()
        {
            return self.clear_timeline_cursor_hover(Some(surface));
        }
        let Some(state) = self.state.as_ref() else {
            return self.clear_timeline_cursor_hover(Some(surface));
        };
        let viewport = self.visible_viewport(state.timeline_frames);
        let pointer_x = f32::from(position.x);
        let Some(frame) = self.snapped_timeline_frame(pointer_x, bounds, viewport, free) else {
            return self.clear_timeline_cursor_hover(Some(surface));
        };
        let next = TimelineCursorHover {
            surface,
            generation: self.project_generation,
            revision: state.revision,
            viewport,
            frame,
            pointer_x,
            timeline_left: f32::from(bounds.origin.x),
            timeline_width: f32::from(bounds.size.width),
        };
        let visual_changed = self.interaction.timeline_cursor_hover.is_none_or(|prev| {
            prev.surface != next.surface
                || prev.generation != next.generation
                || prev.revision != next.revision
                || prev.viewport != next.viewport
                || prev.frame != next.frame
        });
        self.interaction.timeline_cursor_hover = Some(next);
        visual_changed
    }

    pub(in crate::editor) fn clear_timeline_cursor_hover(
        &mut self,
        surface: Option<TimelineHoverSurface>,
    ) -> bool {
        let should_clear = match (surface, self.interaction.timeline_cursor_hover) {
            (None, Some(_)) => true,
            (Some(target), Some(current)) => current.surface == target,
            (_, None) => false,
        };
        if should_clear {
            self.interaction.timeline_cursor_hover = None;
        }
        should_clear
    }

    pub(in crate::editor) fn refresh_timeline_cursor_hover_modifiers(
        &mut self,
        free: bool,
    ) -> bool {
        let Some(current) = self.interaction.timeline_cursor_hover else {
            return false;
        };
        if !self.timeline_cursor_hover_allowed() {
            self.interaction.timeline_cursor_hover = None;
            return true;
        }
        let Some(state) = self.state.as_ref() else {
            self.interaction.timeline_cursor_hover = None;
            return true;
        };
        let viewport = self.visible_viewport(state.timeline_frames);
        if current.generation != self.project_generation
            || current.revision != state.revision
            || current.viewport != viewport
        {
            self.interaction.timeline_cursor_hover = None;
            return true;
        }
        let bounds = Bounds::new(
            gpui::point(px(current.timeline_left), px(0.0)),
            gpui::size(px(current.timeline_width), px(1.0)),
        );
        let Some(frame) = self.snapped_timeline_frame(current.pointer_x, bounds, viewport, free)
        else {
            self.interaction.timeline_cursor_hover = None;
            return true;
        };
        if frame == current.frame {
            return false;
        }
        self.interaction.timeline_cursor_hover = Some(TimelineCursorHover { frame, ..current });
        true
    }

    pub(in crate::editor) fn displayed_timeline_cursor_hover(
        &self,
        surface: TimelineHoverSurface,
        viewport: Viewport,
    ) -> Option<u64> {
        if !self.timeline_cursor_hover_allowed() {
            return None;
        }
        let state = self.state.as_ref()?;
        let hover = self.interaction.timeline_cursor_hover?;
        (hover.surface == surface
            && hover.generation == self.project_generation
            && hover.revision == state.revision
            && hover.viewport == viewport)
            .then_some(hover.frame)
    }

    /// Paint a translucent top marker triangle and full-height vertical guide
    /// strictly inside the ruler or locator strip.
    pub(in crate::editor) fn timeline_cursor_hover_overlay(
        &self,
        surface: TimelineHoverSurface,
        viewport: Viewport,
        theme: impl theme::ThemeSource,
    ) -> Option<Div> {
        let frame = self.displayed_timeline_cursor_hover(surface, viewport)?;
        let position = viewport.fraction(frame)?;
        let color = theme::time_position_marker_color(theme);
        let (line_selector, marker_selector, bottom_aligned) = match surface {
            TimelineHoverSurface::Ruler => {
                ("ruler-hover-cursor-line", "ruler-hover-cursor-marker", true)
            }
            TimelineHoverSurface::BottomRuler => (
                "bottom-ruler-hover-cursor-line",
                "bottom-ruler-hover-cursor-marker",
                true,
            ),
            TimelineHoverSurface::LocatorStrip => (
                "locator-strip-hover-cursor-line",
                "locator-strip-hover-cursor-marker",
                false,
            ),
        };
        let line = div()
            .debug_selector(move || line_selector.into())
            .absolute()
            .top_0()
            .bottom_0()
            .w(px(1.0))
            .when(position == 1.0, |d| d.right_0())
            .when(position != 1.0, |d| d.left(relative(position)))
            .bg(rgb(color));
        let marker = time_position_marker(
            marker_selector.into(),
            position,
            TimeMarkerEndpoint::Point,
            TimeMarkerEdge::Top,
            color,
        )
        .map(|marker| {
            div()
                .absolute()
                .left_0()
                .right_0()
                .h(px(TIME_POSITION_MARKER_HEIGHT))
                .when(bottom_aligned, |d| d.bottom_0())
                .when(!bottom_aligned, |d| d.top_0())
                .child(marker)
        });
        Some(
            div()
                .absolute()
                .inset_0()
                .opacity(HOVER_PREVIEW_OPACITY)
                .child(line)
                .children(marker),
        )
    }
}

#[cfg(all(test, not(feature = "ui-test-support")))]
mod tests {
    use super::*;
    use crate::editor::musical_time::SnapGrid;

    #[test]
    fn snapped_timeline_frame_respects_grid_inversion_clamping_and_malformed_inputs() {
        let project = hex_project::Project::new(48_000).unwrap();
        let viewport = Viewport {
            start: 0,
            length: 192_000,
        };
        let snapped = snapped_timeline_frame_in_project(
            &project,
            SnapGrid::Quarter,
            100.0 + 400.0 * 0.313,
            100.0,
            400.0,
            viewport,
            false,
        )
        .unwrap();
        let free = snapped_timeline_frame_in_project(
            &project,
            SnapGrid::Quarter,
            100.0 + 400.0 * 0.313,
            100.0,
            400.0,
            viewport,
            true,
        )
        .unwrap();
        assert_ne!(snapped, free);
        // 120 BPM @ 48 kHz = 24,000 frames/beat; 0.313 * 192,000 = 60,096 rounds to beat 3 (72,000).
        assert_eq!(snapped, 72_000);
        // Leading buffer to the left of timeline_left clamps to viewport.start.
        assert_eq!(
            snapped_timeline_frame_in_project(
                &project,
                SnapGrid::Quarter,
                92.0,
                100.0,
                400.0,
                viewport,
                false,
            ),
            Some(0)
        );
        // Off-grid viewport edges clamp snapped frames to [viewport.start, viewport.end].
        let zoomed = Viewport {
            start: 100,
            length: 2_000,
        };
        assert_eq!(
            snapped_timeline_frame_in_project(
                &project,
                SnapGrid::Quarter,
                100.0,
                100.0,
                400.0,
                zoomed,
                false,
            ),
            Some(100)
        );
        // Malformed inputs return None without panicking.
        assert!(
            snapped_timeline_frame_in_project(
                &project,
                SnapGrid::Quarter,
                f32::NAN,
                100.0,
                400.0,
                viewport,
                false,
            )
            .is_none()
        );
        assert!(
            snapped_timeline_frame_in_project(
                &project,
                SnapGrid::Quarter,
                150.0,
                100.0,
                0.0,
                viewport,
                false,
            )
            .is_none()
        );
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
mod ui_tests {
    use super::*;
    use crate::editor::clip_drag_ui_test::editor_window;
    use crate::editor::musical_time::SnapGrid;
    use gpui::{
        Modifiers, ModifiersChangedEvent, MouseButton, TestAppContext, VisualTestContext, point,
    };
    use hex_project::{BeatTime, Command, Created, Editor, Project};
    use std::sync::Arc;

    fn project_with_tracks_and_locator(track_count: usize) -> (Project, Vec<hex_project::TrackId>) {
        let mut model = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        let mut tracks = Vec::with_capacity(track_count);
        for index in 0..track_count {
            let Created::Track(track) = model
                .execute(Command::from(hex_project::TrackCommand::AddTrack {
                    name: format!("track {index}"),
                }))
                .unwrap()
            else {
                panic!("track");
            };
            model
                .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
                    track,
                    start: BeatTime::ZERO,
                    length: BeatTime::from_quarters(8).unwrap(),
                }))
                .unwrap();
            tracks.push(track);
        }
        model
            .execute(Command::from(
                hex_project::SectionCommand::AddArrangementLocator { frame: 0 },
            ))
            .unwrap();
        (model.project().clone(), tracks)
    }

    #[gpui::test]
    fn ruler_and_locator_strip_hover_preview_snaps_and_stays_inside_strip(cx: &mut TestAppContext) {
        cx.update(crate::editor::bind_editor_keys);
        let (project, _) = project_with_tracks_and_locator(2);
        let (handle, editor) = editor_window(cx, project, Arc::default());
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.update(|window, _| window.activate_window());
        visual.run_until_parked();

        let ruler = visual.debug_bounds("timeline-ruler").unwrap();
        let strip = visual.debug_bounds("arrangement-locator-strip").unwrap();
        let buffer = visual.debug_bounds("arrangement-leading-buffer").unwrap();

        // Hovering over ruler renders snapped preview inside ruler only.
        let ruler_pt = point(ruler.left() + ruler.size.width * 0.313, ruler.center().y);
        let (expected_snapped, expected_free) = editor.read_with(&visual, |view, _| {
            let state = view.state.as_ref().unwrap();
            let viewport = view.visible_viewport(state.timeline_frames);
            let snapped = view
                .snapped_timeline_frame(f32::from(ruler_pt.x), ruler, viewport, false)
                .unwrap();
            let free = view
                .snapped_timeline_frame(f32::from(ruler_pt.x), ruler, viewport, true)
                .unwrap();
            assert_ne!(snapped, free);
            (snapped, free)
        });
        visual.simulate_mouse_move(ruler_pt, None, Modifiers::default());
        visual.run_until_parked();
        editor.read_with(&visual, |view, _| {
            let hover = view.interaction.timeline_cursor_hover.expect("ruler hover");
            assert_eq!(hover.surface, TimelineHoverSurface::Ruler);
            assert_eq!(hover.frame, expected_snapped);
        });
        let ruler_line = visual
            .debug_bounds("ruler-hover-cursor-line")
            .expect("ruler hover line");
        let ruler_marker = visual
            .debug_bounds("ruler-hover-cursor-marker")
            .expect("ruler hover marker");
        assert!(ruler_line.top() >= ruler.top() && ruler_line.bottom() <= ruler.bottom());
        assert!(ruler_marker.top() >= ruler.top() && ruler_marker.bottom() <= ruler.bottom());
        assert!(
            visual
                .debug_bounds("locator-strip-hover-cursor-line")
                .is_none()
        );

        // Holding Cmd while hovering immediately unsnaps the preview frame.
        let cmd = Modifiers {
            platform: true,
            ..Modifiers::default()
        };
        visual.simulate_event(ModifiersChangedEvent {
            modifiers: cmd,
            ..Default::default()
        });
        visual.run_until_parked();
        editor.read_with(&visual, |view, _| {
            assert_eq!(
                view.interaction.timeline_cursor_hover.unwrap().frame,
                expected_free
            );
        });

        // Moving into the locator strip transfers preview cleanly to the strip only.
        let strip_pt = point(strip.left() + strip.size.width * 0.613, strip.center().y);
        visual.simulate_mouse_move(strip_pt, None, Modifiers::default());
        visual.run_until_parked();
        editor.read_with(&visual, |view, _| {
            let hover = view.interaction.timeline_cursor_hover.expect("strip hover");
            assert_eq!(hover.surface, TimelineHoverSurface::LocatorStrip);
        });
        let strip_line = visual
            .debug_bounds("locator-strip-hover-cursor-line")
            .expect("strip hover line");
        let strip_marker = visual
            .debug_bounds("locator-strip-hover-cursor-marker")
            .expect("strip hover marker");
        assert!(strip_line.top() >= strip.top() && strip_line.bottom() <= strip.bottom());
        assert!(strip_marker.top() >= strip.top() && strip_marker.bottom() <= strip.bottom());
        assert!(visual.debug_bounds("ruler-hover-cursor-line").is_none());

        // Hovering inside the leading buffer previews frame 0.
        let buffer_pt = point(buffer.center().x, strip.center().y);
        visual.simulate_mouse_move(buffer_pt, None, Modifiers::default());
        visual.run_until_parked();
        editor.read_with(&visual, |view, _| {
            assert_eq!(view.interaction.timeline_cursor_hover.unwrap().frame, 0);
        });

        // Moving down onto the track body clears the hover preview.
        let body = visual.debug_bounds("arrangement-content").unwrap();
        visual.simulate_mouse_move(body.center(), None, Modifiers::default());
        visual.run_until_parked();
        editor.read_with(&visual, |view, _| {
            assert!(view.interaction.timeline_cursor_hover.is_none());
        });
        assert!(visual.debug_bounds("ruler-hover-cursor-line").is_none());
        assert!(
            visual
                .debug_bounds("locator-strip-hover-cursor-line")
                .is_none()
        );
    }

    #[gpui::test]
    fn locator_strip_places_global_cursor_and_creates_all_track_time_selections(
        cx: &mut TestAppContext,
    ) {
        cx.update(crate::editor::bind_editor_keys);
        let (project, tracks) = project_with_tracks_and_locator(3);
        let locator_id = project.arrangement_locators()[0].id();
        let (handle, editor) = editor_window(cx, project, Arc::default());
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.update(|window, _| window.activate_window());
        visual.run_until_parked();

        let strip = visual.debug_bounds("arrangement-locator-strip").unwrap();
        let name_selector =
            Box::leak(format!("locator-name-{}", locator_id.value()).into_boxed_str());
        let name_bounds = visual.debug_bounds(name_selector).unwrap();
        // Empty space to the right of a short locator label must not be occluded.
        let click_x = (name_bounds.right() + px(40.0)).max(strip.left() + strip.size.width * 0.25);
        let click_pt = point(click_x, strip.center().y);
        let expected_snapped = editor.read_with(&visual, |view, _| {
            let state = view.state.as_ref().unwrap();
            let viewport = view.visible_viewport(state.timeline_frames);
            view.snapped_timeline_frame(f32::from(click_pt.x), strip, viewport, false)
                .unwrap()
        });

        // 1. Stationary click places a global project-scope cursor across all tracks.
        visual.simulate_mouse_down(click_pt, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_up(click_pt, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        editor.read_with(&visual, |view, _| {
            assert!(view.interaction.time_selection_project_scope);
            assert_eq!(
                view.interaction.edit_cursor.expect("cursor").frame,
                expected_snapped
            );
            assert!(view.normalized_time_selection().is_none());
            assert!(view.selected_track.is_none());
            assert!(view.selected_clip.is_none());
            assert_eq!(view.playback_start_frame(), expected_snapped);
        });
        for track in &tracks {
            let sel = Box::leak(format!("edit-cursor-line-{}", track.value()).into_boxed_str());
            assert!(
                visual.debug_bounds(sel).is_some(),
                "global cursor line must render on every track"
            );
        }
        assert!(visual.debug_bounds("main-project-edit-cursor").is_some());

        // Pressing `e` splits clips across all tracks at the placed global cursor.
        crate::editor::cut_tool::tap_e(&mut visual);
        editor.update(&mut visual, |view, _| {
            assert!(matches!((view.test_probes.last_enqueued_edit.as_ref()).as_ref().and_then(|c| c.as_clip()),
                Some(hex_project::ClipCommand::SplitTracksAtFrame { tracks: split_tracks, frame })
                    if split_tracks == &tracks && *frame == expected_snapped
            ));
            view.test_probes.last_enqueued_edit = None;
        });

        // 2. Dragging across the locator strip creates an all-track time selection.
        let drag_start = point(strip.left() + strip.size.width * 0.2, strip.center().y);
        let drag_end = point(strip.left() + strip.size.width * 0.65, strip.center().y);
        visual.simulate_mouse_down(drag_start, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(drag_end, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_up(drag_end, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        editor.read_with(&visual, |view, _| {
            let range = view
                .normalized_time_selection()
                .expect("global time selection");
            assert!(view.interaction.time_selection_project_scope);
            assert_eq!(range.tracks(), tracks.as_slice());
            assert!(range.start() < range.end());
            assert!(view.selected_track.is_none());
        });
        for track in &tracks {
            let sel = Box::leak(format!("edit-time-selection-{}", track.value()).into_boxed_str());
            assert!(
                visual.debug_bounds(sel).is_some(),
                "global time selection must render on every track"
            );
        }
        assert!(visual.debug_bounds("main-project-time-selection").is_some());
        visual.simulate_keystrokes("cmd-c");
        editor.read_with(&visual, |view, _| {
            assert_eq!(view.test_probes.last_time_request, Some(("copy", None)));
        });

        // 3. Shift-click extends from the existing cursor into an all-track selection.
        let anchor_pt = point(strip.left() + strip.size.width * 0.25, strip.center().y);
        let extend_pt = point(strip.left() + strip.size.width * 0.75, strip.center().y);
        visual.simulate_mouse_down(anchor_pt, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_up(anchor_pt, MouseButton::Left, Modifiers::default());
        let anchor_frame = editor.read_with(&visual, |view, _| {
            view.interaction.edit_cursor.unwrap().frame
        });
        let shift = Modifiers {
            shift: true,
            ..Modifiers::default()
        };
        visual.simulate_mouse_down(extend_pt, MouseButton::Left, shift);
        visual.simulate_mouse_up(extend_pt, MouseButton::Left, shift);
        editor.read_with(&visual, |view, _| {
            let range = view
                .normalized_time_selection()
                .expect("shift-extended range");
            assert!(view.interaction.time_selection_project_scope);
            assert_eq!(range.tracks(), tracks.as_slice());
            assert_eq!(range.start(), anchor_frame);
            assert!(range.end() > anchor_frame);
        });

        // 4. Cmd-click inverts snap on locator strip placement.
        editor.update(&mut visual, |view, cx| {
            view.timeline_nav.snap_grid = SnapGrid::Adaptive;
            cx.notify();
        });
        visual.run_until_parked();
        let off_grid = point(strip.left() + strip.size.width * 0.413, strip.center().y);
        let cmd = Modifiers {
            platform: true,
            ..Modifiers::default()
        };
        let (snapped, free) = editor.read_with(&visual, |view, _| {
            let state = view.state.as_ref().unwrap();
            let viewport = view.visible_viewport(state.timeline_frames);
            (
                view.snapped_timeline_frame(f32::from(off_grid.x), strip, viewport, false)
                    .unwrap(),
                view.snapped_timeline_frame(f32::from(off_grid.x), strip, viewport, true)
                    .unwrap(),
            )
        });
        assert_ne!(snapped, free);
        visual.simulate_mouse_down(off_grid, MouseButton::Left, cmd);
        visual.simulate_mouse_up(off_grid, MouseButton::Left, cmd);
        editor.read_with(&visual, |view, _| {
            assert_eq!(view.interaction.edit_cursor.unwrap().frame, free);
        });

        // 5. Clicking the locator's own label still selects the locator instead of replacing cursor.
        visual.simulate_mouse_down(
            name_bounds.center(),
            MouseButton::Left,
            Modifiers::default(),
        );
        visual.simulate_mouse_up(
            name_bounds.center(),
            MouseButton::Left,
            Modifiers::default(),
        );
        editor.read_with(&visual, |view, _| {
            assert_eq!(view.interaction.edit_cursor.unwrap().frame, free);
        });
    }

    #[gpui::test]
    fn empty_project_locator_strip_places_project_point_cursor(cx: &mut TestAppContext) {
        cx.update(crate::editor::bind_editor_keys);
        let (project, _) = project_with_tracks_and_locator(0);
        let (handle, editor) = editor_window(cx, project, Arc::default());
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.update(|window, _| window.activate_window());
        visual.run_until_parked();

        let strip = visual.debug_bounds("arrangement-locator-strip").unwrap();
        let pt = point(strip.left() + strip.size.width * 0.5, strip.center().y);
        let expected = editor.read_with(&visual, |view, _| {
            let state = view.state.as_ref().unwrap();
            let viewport = view.visible_viewport(state.timeline_frames);
            view.snapped_timeline_frame(f32::from(pt.x), strip, viewport, false)
                .unwrap()
        });
        visual.simulate_mouse_down(pt, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_up(pt, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        editor.read_with(&visual, |view, _| {
            let cursor = view.project_point_cursor().expect("project point cursor");
            assert_eq!(cursor.frame, expected);
            assert!(view.interaction.time_selection.is_none());
            assert!(!view.interaction.time_selection_project_scope);
        });
        assert!(visual.debug_bounds("project-edit-cursor-line").is_some());
    }
}
