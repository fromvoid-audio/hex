//! Tap E to split, hold E to cut wherever the pointer clicks.
//!
//! The key press splits at once, so a tap never waits to learn whether it is a
//! hold. Holding, or clicking while E is down, takes that first split back and
//! starts cutting. The menu and command palette run the same split action with
//! no key down, so only a real key press can start a hold.
use super::{EditorMode, EditorView, clip_selection::ClipSelection, display_error::DisplayError};
use crate::theme;
use gpui::{
    Bounds, Context, Div, MouseDownEvent, MouseExitEvent, MouseMoveEvent, Pixels, Point, Task,
    Window, canvas, div, fill, point, prelude::*, px, rgb, size,
};
use hex_project::{ClipId, SplitTarget, TrackId};
use hex_session::service::Request;
use std::time::Duration;

/// Longer than a deliberate tap, short enough not to be waited for.
const HOLD_DELAY: Duration = Duration::from_millis(250);

#[derive(Default)]
pub(super) struct State {
    /// E went down and its split action has not run yet.
    key_pressed: bool,
    hold: Option<Hold>,
    /// The cut line drawn by the last frame.
    #[cfg(test)]
    painted_line: std::rc::Rc<std::cell::Cell<Option<Bounds<Pixels>>>>,
}

struct Hold {
    cutting: bool,
    before: BeforeSplit,
    /// Generation and revision produced by this key press's split.
    split: Option<(u64, u64)>,
    _timer: Task<()>,
}

/// What a split changes outside the project.
struct BeforeSplit {
    error: Option<DisplayError>,
    track: Option<TrackId>,
    clip: Option<ClipId>,
    clips: ClipSelection,
}

impl State {
    pub(super) fn held(&self) -> bool {
        self.hold.is_some()
    }

    pub(super) fn cutting(&self) -> bool {
        self.hold.as_ref().is_some_and(|hold| hold.cutting)
    }
}

impl EditorView {
    /// Note every key press before its action runs.
    pub(super) fn note_cut_key(&mut self, pressed: bool, window: &Window) {
        self.interaction.cut_tool.key_pressed = pressed
            && self.mode == EditorMode::Arrangement
            && !self.tracks.automation_view.enabled
            && self.time_selection_tool_has_focus(window);
    }

    pub(super) fn split_action(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let key_pressed = std::mem::take(&mut self.interaction.cut_tool.key_pressed);
        if self.interaction.cut_tool.held() {
            // Key repeat. The first press already split.
            return;
        }
        if self.midi_editor.focus.is_focused(window) {
            self.split_piano_notes();
            return;
        }
        if self.split_section_at_cursor(window) {
            return;
        }
        let before = BeforeSplit {
            error: self.error.clone(),
            track: self.selected_track,
            clip: self.selected_clip,
            clips: self.interaction.clip_selection.clone(),
        };
        // A split is only admitted when no edit is pending, so its revision
        // is the next one.
        let was_pending = self.edit_pending();
        self.split_arrangement_clips(window, cx);
        let split = self
            .state
            .as_ref()
            .filter(|_| !was_pending && self.edit_pending())
            .map(|state| (self.project_generation, state.revision.saturating_add(1)));
        if !key_pressed
            || self.arrangement_range_override_held()
            || self.interaction.gain_brush.armed.is_some()
            || self.interaction.pointer_down.is_some()
            || cx.has_active_drag()
        {
            return;
        }
        let timer = cx.spawn(async move |view, cx| {
            cx.background_executor().timer(HOLD_DELAY).await;
            let _ = view.update(cx, |view, cx| view.start_cutting(cx));
        });
        self.interaction.cut_tool.hold = Some(Hold {
            cutting: false,
            before,
            split,
            _timer: timer,
        });
        self.arm_header_momentary_blur(window, cx);
    }

    fn start_cutting(&mut self, cx: &mut Context<Self>) {
        let Some(hold) = self
            .interaction
            .cut_tool
            .hold
            .as_mut()
            .filter(|hold| !hold.cutting)
        else {
            return;
        };
        hold.cutting = true;
        let split = hold.split.take();
        let before = &mut hold.before;
        self.error = before.error.take();
        self.selected_track = before.track;
        self.selected_clip = before.clip;
        self.interaction.clip_selection = std::mem::take(&mut before.clips);
        if let Some((project_generation, revision)) = split {
            self.enqueue(Request::TakeBackSplit {
                project_generation,
                revision,
            });
        }
        cx.notify();
    }

    /// Return true when a held E owns this press, even if it cuts nothing.
    pub(super) fn cut_at_pointer(
        &mut self,
        event: &MouseDownEvent,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.interaction.cut_tool.held() {
            return false;
        }
        let (x, y) = (f32::from(event.position.x), f32::from(event.position.y));
        let Some((track, lane)) = self.visible_lane_at(x, y) else {
            return self.painted_arrangement_tail(x, y).is_some();
        };
        self.start_cutting(cx);
        if !self.range_input_available() || self.edit_blocked_outside_request_queue() {
            return true;
        }
        let Some(state) = &self.state else {
            return true;
        };
        let viewport = self.visible_viewport(state.timeline_frames);
        let Some(hit) = self.hit_test_lane_clip(
            track,
            event.position,
            viewport,
            window.scale_factor(),
            false,
        ) else {
            return true;
        };
        let Some(frame) = self.cursor_frame_at(x, lane, event.modifiers.secondary()) else {
            return true;
        };
        // Earlier cuts may still be on their way. The worker checks this one
        // against their result, so only judge what is already settled.
        if !self.edit_pending() && (frame <= hit.clip_start || frame >= hit.clip_end) {
            self.error = Some("no grid line inside the clip here to cut at".into());
            cx.notify();
            return true;
        }
        self.cancel_duplicate_chain();
        // Address the track, not the clip: the clip under the pointer may be a
        // piece of the split that is being taken back.
        let command = self.arrangement_split_command(SplitTarget::Tracks {
            tracks: vec![track],
            frame,
        });
        self.enqueue(Request::Edit(command));
        cx.notify();
        true
    }

    /// Where a click at `position` would cut, as a line across that lane.
    fn cut_line(&self, position: Point<Pixels>, free: bool, scale: f32) -> Option<Bounds<Pixels>> {
        let (x, y) = (f32::from(position.x), f32::from(position.y));
        let (track, lane) = self.visible_lane_at(x, y)?;
        let viewport = self.visible_viewport(self.state.as_ref()?.timeline_frames);
        let hit = self.hit_test_lane_clip(track, position, viewport, scale, false)?;
        let frame = self.cursor_frame_at(x, lane, free)?;
        if frame <= hit.clip_start || frame >= hit.clip_end {
            return None;
        }
        let left = lane.left + viewport.fraction(frame)? * lane.width;
        Some(Bounds::new(
            point(px((left * scale).round() / scale), px(lane.top)),
            size(px(1.0), px(lane.height)),
        ))
    }

    /// Draw the line at the pointer's current place on every frame, so it also
    /// follows scrolling and zooming. Only a move that shifts it repaints.
    pub(super) fn cut_line_layer(&self, cx: &Context<Self>) -> Option<Div> {
        if !self.interaction.cut_tool.cutting() {
            return None;
        }
        let owner = cx.entity();
        let theme = theme::ActiveTheme::get(cx);
        #[cfg(test)]
        let painted_line = std::rc::Rc::clone(&self.interaction.cut_tool.painted_line);
        let line_at = move |view: &Self, position, window: &Window| {
            view.cut_line(
                position,
                window.modifiers().secondary(),
                window.scale_factor(),
            )
        };
        let line = canvas(
            |_, _, _| (),
            move |_, _, window, cx| {
                let line = line_at(owner.read(cx), window.mouse_position(), window)
                    .filter(|_| window.is_window_hovered());
                #[cfg(test)]
                painted_line.set(line);
                if let Some(line) = line {
                    // A dark edge keeps the line readable on any clip color.
                    let edge = Bounds::new(
                        point(line.left() - px(1.0), line.top()),
                        size(line.size.width + px(2.0), line.size.height),
                    );
                    let background = theme::color_in(theme, theme::PaletteRole::Background);
                    let foreground = theme::time_position_marker_color(theme);
                    window.paint_quad(fill(edge, rgb(background)));
                    window.paint_quad(fill(line, rgb(foreground)));
                }
                window.on_mouse_event({
                    let owner = owner.clone();
                    move |event: &MouseMoveEvent, phase, window, cx| {
                        if phase.capture()
                            && line_at(owner.read(cx), event.position, window) != line
                        {
                            owner.update(cx, |_, cx| cx.notify());
                        }
                    }
                });
                window.on_mouse_event(move |_: &MouseExitEvent, phase, _, cx| {
                    if phase.capture() && line.is_some() {
                        owner.update(cx, |_, cx| cx.notify());
                    }
                });
            },
        );
        Some(div().absolute().inset_0().child(line.absolute().inset_0()))
    }

    pub(super) fn cut_key_up(&mut self, key: &str, cx: &mut Context<Self>) -> bool {
        if !key.eq_ignore_ascii_case("e") {
            return false;
        }
        self.interaction.cut_tool.key_pressed = false;
        if self.interaction.cut_tool.hold.take().is_none() {
            return false;
        }
        self.interaction.momentary_tool_blur = None;
        cx.notify();
        true
    }
}

/// Press and release E, as a keyboard does. `simulate_keystrokes` never
/// releases, which now means holding the cut tool.
#[cfg(all(test, feature = "ui-test-support"))]
pub(super) fn tap_e(visual: &mut gpui::VisualTestContext) {
    visual.simulate_keystrokes("e");
    visual.simulate_event(gpui::KeyUpEvent {
        keystroke: gpui::Keystroke::parse("e").unwrap(),
    });
    visual.run_until_parked();
}

#[cfg(all(test, feature = "ui-test-support"))]
mod tests {
    use super::*;
    use crate::editor::clip_drag_ui_test::{pump_move, upper_rail_owned_fixture};
    use gpui::{
        CursorStyle, Entity, KeyDownEvent, KeyUpEvent, Keystroke, Modifiers, MouseButton, Pixels,
        Point, TestAppContext, VisualTestContext, point, px,
    };

    struct Fixture {
        _files: std::sync::Arc<crate::editor::test_environment::Environment>,
        visual: VisualTestContext,
        editor: Entity<EditorView>,
        track: TrackId,
    }

    impl Fixture {
        /// One two-second clip with the edit cursor at half a second.
        fn new(cx: &mut TestAppContext) -> Self {
            let (files, handle, editor) = upper_rail_owned_fixture(cx);
            let visual = VisualTestContext::from_window(handle, cx);
            visual.run_until_parked();
            let track = editor.read_with(&visual, |v, _| {
                let project = &v.state.as_ref().unwrap().project;
                project
                    .tracks()
                    .iter()
                    .find(|t| !t.clips().is_empty())
                    .unwrap()
                    .id()
            });
            let mut fixture = Self {
                _files: files,
                visual,
                editor,
                track,
            };
            pump_move(&fixture.editor, &mut fixture.visual);
            let at = fixture.at(24_000, 0.7);
            fixture.click(at);
            fixture
        }

        fn at(&self, frame: u64, height: f32) -> Point<Pixels> {
            self.editor.read_with(&self.visual, |v, _| {
                let lane = v.timeline_caches.drag_lanes[&self.track];
                let view = v.visible_viewport(v.state.as_ref().unwrap().timeline_frames);
                let x = (frame - view.start) as f32 / view.length as f32;
                point(
                    px(lane.left + x * lane.width),
                    px(lane.top + lane.height * height),
                )
            })
        }

        fn click(&mut self, at: Point<Pixels>) {
            // Free of the grid, so frames can be compared closely.
            let modifiers = Modifiers::secondary_key();
            self.visual.simulate_mouse_move(at, None, modifiers);
            self.visual
                .simulate_mouse_down(at, MouseButton::Left, modifiers);
            self.visual
                .simulate_mouse_up(at, MouseButton::Left, modifiers);
            self.visual.run_until_parked();
        }

        fn key(&mut self, down: bool) {
            let keystroke = Keystroke::parse("e").unwrap();
            if down {
                self.visual.simulate_event(KeyDownEvent {
                    keystroke,
                    is_held: false,
                });
            } else {
                self.visual.simulate_event(KeyUpEvent { keystroke });
            }
            self.visual.run_until_parked();
        }

        fn wait(&mut self, time: Duration) {
            self.visual.executor().advance_clock(time);
            self.visual.run_until_parked();
        }

        fn settle(&mut self) {
            pump_move(&self.editor, &mut self.visual);
        }

        /// Start of every piece after the first, to the nearest 500 frames.
        fn cuts(&self) -> Vec<u64> {
            self.editor.read_with(&self.visual, |v, _| {
                let project = &v.state.as_ref().unwrap().project;
                let clips = project.track(self.track).unwrap().clips();
                let mut starts: Vec<_> = clips.iter().map(|c| c.start()).collect();
                starts.sort_unstable();
                starts[1..]
                    .iter()
                    .map(|start| (start + 250) / 500 * 500)
                    .collect()
            })
        }

        fn history(&self) -> (usize, usize) {
            self.editor.read_with(&self.visual, |v, _| {
                (v.history_summary.undo.len(), v.history_summary.redo.len())
            })
        }

        fn cutting(&self) -> bool {
            self.editor
                .read_with(&self.visual, |v, _| v.interaction.cut_tool.cutting())
        }
    }

    #[gpui::test]
    fn tapping_e_splits_on_key_down_and_keeps_the_split(cx: &mut TestAppContext) {
        let mut f = Fixture::new(cx);
        let (undo, _) = f.history();
        f.key(true);
        f.settle();
        assert_eq!(f.cuts(), [24_000]);
        f.key(false);
        f.wait(HOLD_DELAY * 2);
        f.settle();
        assert_eq!((f.cuts(), f.history()), (vec![24_000], (undo + 1, 0)));
        assert!(!f.cutting());
        // Released, so a click is an ordinary click again.
        let at = f.at(60_000, 0.7);
        f.click(at);
        f.settle();
        assert_eq!(f.cuts(), [24_000]);
    }

    #[gpui::test]
    fn holding_e_takes_the_split_back_and_cuts_at_every_click(cx: &mut TestAppContext) {
        let mut f = Fixture::new(cx);
        let before = f.history();
        let selection = |f: &Fixture| {
            f.editor.read_with(&f.visual, |v, _| {
                (
                    v.selected_track,
                    v.selected_clip,
                    v.interaction.time_selection,
                )
            })
        };
        let selected = selection(&f);
        f.key(true);
        f.settle();
        assert_eq!(f.cuts(), [24_000]);
        f.wait(HOLD_DELAY);
        f.settle();
        assert!(f.cuts().is_empty());
        assert_eq!(f.history(), before);
        assert!(selection(&f) == selected);
        let body = f.at(48_000, 0.7);
        f.visual
            .simulate_mouse_move(body, None, Modifiers::default());
        f.visual.run_until_parked();
        assert_eq!(f.visual.rendered_cursor_style(), Some(CursorStyle::Split));

        // Body, header, then two more without waiting for the first cuts.
        f.click(body);
        f.settle();
        // Key repeat must not split at the edit cursor again.
        f.key(true);
        for (frame, height) in [(72_000, 0.05), (12_000, 0.7), (84_000, 0.7)] {
            let at = f.at(frame, height);
            f.click(at);
        }
        f.settle();
        assert_eq!(f.cuts(), [12_000, 48_000, 72_000, 84_000]);
        assert_eq!(f.history(), (before.0 + 4, 0));
        assert!(selection(&f) == selected);
        f.key(false);
        assert!(!f.cutting());
        assert_ne!(f.visual.rendered_cursor_style(), Some(CursorStyle::Split));
    }

    #[gpui::test]
    fn clicking_before_the_hold_time_cuts_only_at_the_pointer(cx: &mut TestAppContext) {
        let mut f = Fixture::new(cx);
        let (undo, _) = f.history();
        f.key(true);
        let at = f.at(60_000, 0.7);
        f.click(at);
        f.key(false);
        f.settle();
        assert_eq!((f.cuts(), f.history()), (vec![60_000], (undo + 1, 0)));
    }

    #[gpui::test]
    fn empty_space_is_left_alone_and_a_short_piece_is_removed(cx: &mut TestAppContext) {
        let mut f = Fixture::new(cx);
        let before = f.history();
        f.key(true);
        f.wait(HOLD_DELAY);
        f.settle();
        let empty = f.at(110_000, 0.7);
        f.click(empty);
        f.settle();
        assert_eq!(f.history(), before);
        let edge = f.at(95_500, 0.7);
        f.click(edge);
        f.settle();
        assert!(f.cuts().is_empty());
        let end = f.editor.read_with(&f.visual, |v, _| {
            let project = &v.state.as_ref().unwrap().project;
            let clip = &project.track(f.track).unwrap().clips()[0];
            clip.start() + clip.duration()
        });
        assert!((95_300..95_700).contains(&end), "{end}");
        assert_eq!(f.history(), (before.0 + 1, 0));
    }

    #[gpui::test]
    fn the_menu_and_losing_focus_never_leave_the_tool_on(cx: &mut TestAppContext) {
        let mut f = Fixture::new(cx);
        f.visual
            .update(|window, cx| window.dispatch_action(Box::new(crate::editor::SplitClip), cx));
        f.settle();
        f.wait(HOLD_DELAY * 2);
        assert_eq!(f.cuts(), [24_000]);
        assert!(!f.cutting());

        f.visual.update(|window, _| window.activate_window());
        f.visual.run_until_parked();
        f.key(true);
        f.wait(HOLD_DELAY);
        assert!(f.cutting());
        f.visual.deactivate_window();
        assert!(!f.cutting());
        f.visual.update(|window, _| window.activate_window());
        f.visual.run_until_parked();

        f.key(true);
        assert!(
            f.editor
                .read_with(&f.visual, |v, _| v.interaction.cut_tool.held())
        );
        f.editor.update(&mut f.visual, |v, cx| {
            v.set_mode(EditorMode::Session);
            cx.notify();
        });
        f.wait(HOLD_DELAY);
        assert!(!f.cutting());
    }

    #[gpui::test]
    fn releasing_e_ends_the_tool_at_once_even_with_command_down(cx: &mut TestAppContext) {
        let mut f = Fixture::new(cx);
        f.key(true);
        f.wait(HOLD_DELAY);
        let at = f.at(48_000, 0.7);
        for modifiers in [Modifiers::secondary_key(), Modifiers::default()] {
            f.visual.simulate_modifiers_change(modifiers);
            f.visual.simulate_mouse_move(at, None, modifiers);
            f.visual.run_until_parked();
            assert!(f.cutting(), "{modifiers:?}");
        }
        f.visual
            .simulate_modifiers_change(Modifiers::secondary_key());
        f.visual.simulate_event(KeyUpEvent {
            keystroke: Keystroke {
                modifiers: Modifiers::secondary_key(),
                ..Keystroke::parse("e").unwrap()
            },
        });
        f.visual.run_until_parked();
        assert!(!f.cutting());
        assert_ne!(f.visual.rendered_cursor_style(), Some(CursorStyle::Split));
    }

    #[gpui::test]
    fn the_cut_line_follows_the_pointer_and_marks_the_exact_cut(cx: &mut TestAppContext) {
        let mut f = Fixture::new(cx);
        f.visual.update(|window, _| window.activate_window());
        let line = |f: &Fixture| {
            f.editor
                .read_with(&f.visual, |v, _| v.interaction.cut_tool.painted_line.get())
        };
        let hover = |f: &mut Fixture, at, modifiers| {
            f.visual.simulate_modifiers_change(modifiers);
            f.visual.simulate_mouse_move(at, None, modifiers);
            f.visual.run_until_parked();
        };
        let free = Modifiers::secondary_key();
        let near = |line: Option<Bounds<Pixels>>, x: Pixels| {
            line.is_some_and(|line| (line.left() - x).abs() <= px(1.0))
        };
        let first = f.at(48_500, 0.7);
        hover(&mut f, first, free);
        assert_eq!(line(&f), None);

        f.key(true);
        f.wait(HOLD_DELAY);
        f.settle();
        hover(&mut f, first, free);
        assert!(near(line(&f), first.x), "{:?} {first:?}", line(&f));
        // Without moving, letting go of Command snaps it to the grid.
        let snapped = f.at(48_000, 0.7);
        f.visual.simulate_modifiers_change(Modifiers::default());
        f.visual.run_until_parked();
        assert!(near(line(&f), snapped.x), "{:?} {snapped:?}", line(&f));

        // Header and body alike, and the click lands on the line.
        let second = f.at(70_000, 0.05);
        hover(&mut f, second, free);
        let marked = line(&f).unwrap();
        assert!(near(Some(marked), second.x));
        f.click(second);
        f.settle();
        assert_eq!(f.cuts().len(), 1);
        let cut = f.at(f.cuts()[0], 0.05);
        assert!(near(Some(marked), cut.x), "{marked:?} {cut:?}");

        let empty = f.at(110_000, 0.7);
        hover(&mut f, empty, free);
        assert_eq!(line(&f), None);
    }
}
