//! Compact Arrangement loop-range rail with a control-side preview gesture.
use super::{
    EditorMode, EditorView, ViewState,
    musical_time::{GridLine, SnapGrid},
    session_navigation::Direction,
    viewport::Viewport,
};
use crate::theme;
use gpui::{
    Bounds, Context, CursorStyle, Div, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, canvas, div, prelude::*, px, relative, rgb,
};
use hex_project::LoopRegion;

mod geometry;
mod pending;

pub(super) use geometry::binary_duration;
use geometry::{EditMode, region_edit_mode, stepped_start};

/// Follow is local to the open document. A committed move may need to wait
/// for its audio revision before seeking, but never starts a stopped transport.
#[derive(Default)]
pub(super) enum ScopeFollow {
    #[default]
    Off,
    On,
    AwaitingAudio(super::audio_admission::ProjectRevision),
}

impl ScopeFollow {
    pub(super) fn enabled(&self) -> bool {
        !matches!(self, Self::Off)
    }

    pub(super) fn toggle(&mut self) {
        *self = if self.enabled() { Self::Off } else { Self::On };
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct PendingLoop {
    generation: u64,
    region: LoopRegion,
    toggle: bool,
    follow_move: bool,
    // Key repeats may update this destination while the first move is in flight.
    keyboard_target: Option<LoopRegion>,
    remaining: Option<usize>,
    // Selection intent for automatic focus after a successful section-loop ACK.
    focus_intent: Option<u64>,
    start_intent: Option<u64>,
    launch: Option<super::section_launch::CapturedSectionLaunch>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ProjectionInput {
    frame: u64,
    grid: SnapGrid,
    unsnapped: bool,
    stepped: bool,
    moved: bool,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct LoopRailGesture {
    generation: u64,
    revision: u64,
    loop_region: Option<LoopRegion>,
    viewport: Viewport,
    timeline_left: f32,
    timeline_width: f32,
    mode: EditMode,
    preview: Option<LoopRegion>,
    pointer_down: gpui::Point<gpui::Pixels>,
    last_pointer: gpui::Point<gpui::Pixels>,
    last_projection: Option<ProjectionInput>,
    moved: bool,
    click_disqualified: bool,
    toggle_on_click: bool,
    select_extent_on_click: bool,
}

#[derive(Clone, Copy, Debug)]
enum Hover {
    Paint,
    Move,
    Resize,
}

impl EditorView {
    fn begin_loop_rail_gesture(
        &mut self,
        bounds: Bounds<gpui::Pixels>,
        position: gpui::Point<gpui::Pixels>,
        modifiers: Modifiers,
        viewport: Viewport,
        region: Option<LoopRegion>,
    ) -> bool {
        let x = f32::from(position.x);
        let Some(state) = self.state.as_ref() else {
            return false;
        };
        if self.mode != EditorMode::Arrangement
            || self.edit_pending()
            || self.has_blocking_overlay()
            || self.persistence.opening_project
            || self.persistence.close_prompt_open
            || self.persistence.save_dialog_open
            || self.persistence.export_dialog_open
            || self.interaction.active_clip_drag.is_some()
            || self.browser.active_audio_drag.is_some()
            || self.device_panel.active_native_drag.is_some()
            || self.interaction.active_trim_drag.is_some()
            || self.interaction.active_fade_drag.is_some()
            || self.midi_editor.active_trim_drag.is_some()
            || self.interaction.arrangement_pan.is_some()
            || self.interaction.time_selection_gesture.is_some()
            || self.interaction.time_range_move_gesture.is_some()
            || self.locked_play_start_drag_active()
            || modifiers.alt
            || (cfg!(target_os = "macos") && modifiers.control)
            || !x.is_finite()
            || !f32::from(position.y).is_finite()
        {
            return false;
        }
        let timeline_left = f32::from(bounds.origin.x);
        let timeline_width = f32::from(bounds.size.width);
        let Some(frame) = super::seek::pointer_to_frame(x, timeline_left, timeline_width, viewport)
        else {
            return false;
        };

        if let Some(region) = region
            && let Some(mode) = region_edit_mode(region, viewport, bounds, x)
        {
            self.interaction.loop_rail_gesture = Some(LoopRailGesture {
                generation: self.project_generation,
                revision: state.revision,
                loop_region: Some(region),
                viewport,
                timeline_left,
                timeline_width,
                mode,
                preview: Some(region),
                pointer_down: position,
                last_pointer: position,
                last_projection: None,
                moved: false,
                click_disqualified: false,
                toggle_on_click: modifiers.secondary(),
                select_extent_on_click: super::time_selection::is_extent_selection_click(modifiers),
            });
            return true;
        }

        let Some(anchor) = snap_frame(
            self,
            &state.project,
            frame,
            viewport,
            timeline_width,
            modifiers.secondary(),
        ) else {
            return false;
        };
        self.interaction.loop_rail_gesture = Some(LoopRailGesture {
            generation: self.project_generation,
            revision: state.revision,
            loop_region: region,
            viewport,
            timeline_left,
            timeline_width,
            mode: EditMode::Paint { anchor },
            preview: None,
            pointer_down: position,
            last_pointer: position,
            last_projection: None,
            moved: false,
            click_disqualified: false,
            toggle_on_click: false,
            select_extent_on_click: false,
        });
        true
    }

    fn update_loop_rail_gesture(
        &mut self,
        position: gpui::Point<gpui::Pixels>,
        modifiers: Modifiers,
    ) -> bool {
        let x = f32::from(position.x);
        let Some(mut gesture) = self.interaction.loop_rail_gesture.take() else {
            return false;
        };
        let Some(state) = self.state.as_ref() else {
            return true;
        };
        if self.mode != EditorMode::Arrangement
            || gesture.generation != self.project_generation
            || gesture.revision != state.revision
            || gesture.loop_region != state.project.loop_region()
            || gesture.viewport != self.visible_viewport(state.timeline_frames)
            || modifiers.alt
            || (cfg!(target_os = "macos") && modifiers.control)
            || self.has_blocking_overlay()
            || self.persistence.opening_project
            || self.persistence.close_prompt_open
            || !x.is_finite()
            || !f32::from(position.y).is_finite()
        {
            return true;
        }
        let Some(frame) = super::seek::pointer_to_frame(
            x,
            gesture.timeline_left,
            gesture.timeline_width,
            gesture.viewport,
        ) else {
            self.interaction.loop_rail_gesture = Some(gesture);
            return false;
        };
        gesture.last_pointer = position;
        gesture.moved |= (x - f32::from(gesture.pointer_down.x)).abs() > 3.0;
        // Vertical travel disqualifies a click without qualifying a horizontal move.
        gesture.click_disqualified |= gesture.moved
            || (f32::from(position.y) - f32::from(gesture.pointer_down.y)).abs() > 3.0;
        let input = ProjectionInput {
            frame,
            grid: self.timeline_nav.snap_grid,
            unsnapped: modifiers.secondary(),
            stepped: modifiers.shift,
            moved: gesture.moved,
        };
        if gesture.last_projection == Some(input) {
            self.interaction.loop_rail_gesture = Some(gesture);
            return false;
        }
        gesture.last_projection = Some(input);
        let previous = gesture.preview;
        if let EditMode::Move { original, anchor } = gesture.mode {
            if !gesture.moved {
                self.interaction.loop_rail_gesture = Some(gesture);
                return false;
            }
            let delta = i128::from(frame) - i128::from(anchor);
            let start = if modifiers.shift {
                stepped_start(original, delta)
            } else {
                let candidate = (i128::from(original.start()) + delta).clamp(
                    0,
                    i128::from(u64::MAX - (original.end() - original.start())),
                ) as u64;
                snap_frame(
                    self,
                    &state.project,
                    candidate,
                    gesture.viewport,
                    gesture.timeline_width,
                    modifiers.secondary(),
                )
                .map(|start| start.min(u64::MAX - (original.end() - original.start())))
            };
            gesture.preview = start.and_then(|start| {
                LoopRegion::new(
                    start,
                    start.checked_add(original.end() - original.start())?,
                    original.enabled(),
                )
                .ok()
            });
            let changed = gesture.preview != previous;
            self.interaction.loop_rail_gesture = Some(gesture);
            return changed;
        }
        let Some(frame) = snap_frame(
            self,
            &state.project,
            frame,
            gesture.viewport,
            gesture.timeline_width,
            modifiers.secondary(),
        ) else {
            self.interaction.loop_rail_gesture = Some(gesture);
            return false;
        };
        gesture.preview = match gesture.mode {
            EditMode::Move { .. } => gesture.preview,
            EditMode::Paint { anchor } => {
                let start = anchor.min(frame);
                let end = anchor.max(frame);
                LoopRegion::new(start, end, false).ok()
            }
            EditMode::ResizeStart { fixed_end, enabled } => {
                let candidate = frame.min(fixed_end.saturating_sub(1));
                LoopRegion::new(candidate, fixed_end, enabled).ok()
            }
            EditMode::ResizeEnd {
                fixed_start,
                enabled,
            } => {
                let candidate = frame.max(fixed_start.saturating_add(1));
                LoopRegion::new(fixed_start, candidate, enabled).ok()
            }
        };
        let changed = gesture.preview != previous;
        self.interaction.loop_rail_gesture = Some(gesture);
        changed
    }

    fn finish_loop_rail_gesture(&mut self, event: &MouseUpEvent) -> bool {
        if self.interaction.loop_rail_gesture.is_none() {
            return false;
        }
        let modifiers = event.modifiers;
        self.update_loop_rail_gesture(event.position, modifiers);
        let Some(gesture) = self.interaction.loop_rail_gesture.take() else {
            return true;
        };
        let Some(state) = self.state.as_ref() else {
            return true;
        };
        if gesture.generation != self.project_generation
            || gesture.revision != state.revision
            || gesture.loop_region != state.project.loop_region()
            || self.mode != EditorMode::Arrangement
        {
            return true;
        }
        if !gesture.click_disqualified && gesture.select_extent_on_click {
            if let Some(region) = gesture.loop_region {
                self.select_project_time_range(
                    region.start(),
                    region.end(),
                    gesture.generation,
                    gesture.revision,
                );
            }
            return true;
        }
        if !gesture.click_disqualified && gesture.toggle_on_click && modifiers.secondary() {
            self.toggle_loop();
            return true;
        }
        if !gesture.click_disqualified
            && !gesture.toggle_on_click
            && !modifiers.modified()
            && !matches!(gesture.mode, EditMode::Paint { .. })
            && let Some(region) = gesture.loop_region
        {
            self.interaction.scope_selected = true;
            self.clear_automation_range();
            if event.click_count == 2 {
                self.toggle_loop();
                // The cursor placed below is a newer play start. Keep it when
                // the worker confirms Loop, just like a later ruler click.
                if let Some(pending) = self.interaction.pending_loop.as_mut() {
                    pending.start_intent = self.interaction.selection_intent_epoch;
                }
            }
            self.place_locator_play_start(region.start());
            return true;
        }
        if matches!(gesture.mode, EditMode::Move { .. }) && !gesture.moved {
            return true;
        }
        let Some(region) = gesture.preview else {
            if gesture.moved {
                self.error = Some("scope needs a non-empty time range".into());
            }
            return true;
        };
        if Some(region) == gesture.loop_region {
            return true;
        }
        self.submit_loop_preview(gesture.generation, region);
        true
    }

    pub(super) fn cancel_loop_rail_gesture(&mut self) -> bool {
        self.interaction.loop_rail_gesture.take().is_some()
    }

    /// Once the bar owns the arrows, even a blocked move or a timeline
    /// boundary must not pass the keystroke through to a clip or track.
    pub(super) fn move_selected_scope(
        &mut self,
        direction: Direction,
        window: &gpui::Window,
    ) -> bool {
        if !self.interaction.scope_selected
            || self.mode != EditorMode::Arrangement
            || !self.focus.is_focused(window)
            || !self.loop_shortcut_clear()
        {
            return false;
        }
        let target = self
            .interaction
            .pending_loop
            .and_then(|pending| pending.keyboard_target);
        if target.is_none() && self.loop_edit_gates().iter().any(|(_, active)| *active) {
            return true;
        }
        let Some(state) = self.state() else {
            return true;
        };
        let Some(region) = target.or_else(|| state.project.loop_region()) else {
            return true;
        };
        let length = region.end() - region.start();
        let start = match direction {
            Direction::Up => region.start().checked_add(length),
            Direction::Down => Some(region.start().saturating_sub(length)),
            Direction::Left | Direction::Right => {
                let right = direction == Direction::Right;
                let grid = self.timeline_nav.snap_grid;
                if grid.is_off() {
                    if right {
                        region.start().checked_add(self.step_frames())
                    } else {
                        Some(region.start().saturating_sub(self.step_frames()))
                    }
                } else {
                    self.interaction.loop_rail_bounds.and_then(|bounds| {
                        grid.adjacent_frame(
                            &state.project,
                            region.start(),
                            self.visible_viewport(state.timeline_frames),
                            f32::from(bounds.size.width),
                            right,
                        )
                    })
                }
            }
        };
        if let Some(start) = start.filter(|&start| start != region.start())
            && let Some(end) = start.checked_add(length)
            && let Ok(next) = LoopRegion::new(start, end, region.enabled())
        {
            self.submit_scope_nudge(next);
        }
        true
    }

    pub(super) fn clear_scope_selection(&mut self) -> bool {
        std::mem::take(&mut self.interaction.scope_selected)
    }

    pub(super) fn clear_loop_rail_hover(&mut self) -> bool {
        std::mem::take(&mut self.interaction.loop_rail_hovered)
    }

    pub(super) fn refresh_loop_rail_modifiers(
        &mut self,
        modifiers: Modifiers,
        window: &gpui::Window,
    ) -> bool {
        if !self.focus.is_focused(window) {
            return self.cancel_loop_rail_gesture();
        }
        self.interaction
            .loop_rail_gesture
            .is_some_and(|gesture| self.update_loop_rail_gesture(gesture.last_pointer, modifiers))
    }

    fn loop_rail_hover(&self, x: f32, viewport: Viewport, bounds: Bounds<gpui::Pixels>) -> Hover {
        let Some(region) = self
            .state
            .as_ref()
            .and_then(|state| displayed_region(self, state))
        else {
            return Hover::Paint;
        };
        match region_edit_mode(region, viewport, bounds, x) {
            Some(EditMode::Move { .. }) => Hover::Move,
            Some(EditMode::ResizeStart { .. } | EditMode::ResizeEnd { .. }) => Hover::Resize,
            Some(EditMode::Paint { .. }) | None => Hover::Paint,
        }
    }

    fn loop_rail_hover_allowed(&self) -> bool {
        !self.has_blocking_overlay()
            && !self.persistence.opening_project
            && !self.persistence.close_prompt_open
            && !self.persistence.save_dialog_open
            && !self.persistence.export_dialog_open
    }

    fn update_loop_rail_hover_at(
        &mut self,
        position: gpui::Point<gpui::Pixels>,
        viewport: Viewport,
        bounds: Bounds<gpui::Pixels>,
        pointer_free: bool,
    ) -> bool {
        let (cursor, hovered) = if pointer_free
            && self.loop_rail_hover_allowed()
            && super::arrangement::bounds_or_leading_buffer_contains(bounds, position)
        {
            match self.loop_rail_hover(f32::from(position.x), viewport, bounds) {
                Hover::Paint => (CursorStyle::Crosshair, false),
                Hover::Move => (CursorStyle::OpenHand, true),
                Hover::Resize => (CursorStyle::ResizeLeftRight, true),
            }
        } else {
            (CursorStyle::Crosshair, false)
        };
        let changed = self.interaction.loop_rail_cursor != cursor
            || self.interaction.loop_rail_hovered != hovered;
        self.interaction.loop_rail_cursor = cursor;
        self.interaction.loop_rail_hovered = hovered;
        changed
    }
}

pub(super) fn displayed_region(view: &EditorView, state: &ViewState) -> Option<LoopRegion> {
    let current_region = state.project.loop_region();
    let gesture = view.interaction.loop_rail_gesture.filter(|gesture| {
        gesture.generation == view.project_generation
            && gesture.revision == state.revision
            && gesture.loop_region == state.project.loop_region()
            && view.mode == EditorMode::Arrangement
    });
    gesture
        .and_then(|gesture| gesture.preview)
        .or_else(|| {
            view.interaction
                .pending_loop
                .and_then(|pending| pending.keyboard_target)
        })
        .or_else(|| view.pending_loop_region())
        .or(current_region)
}

pub(super) fn view(
    view: &EditorView,
    state: &ViewState,
    viewport: Viewport,
    grid: &[GridLine],
    window: &gpui::Window,
    cx: &mut Context<EditorView>,
) -> Div {
    let active_theme = theme::ActiveTheme::get(cx);
    let current_region = state.project.loop_region();
    let shown_region = displayed_region(view, state);
    let bar_hovered = view.interaction.loop_rail_gesture.is_some()
        || (view.interaction.loop_rail_hovered
            && view.loop_rail_hover_allowed()
            && !window.is_pointer_dragging()
            && shown_region.is_some_and(|region| {
                view.interaction.loop_rail_bounds.is_some_and(|bounds| {
                    let pointer = window.mouse_position();
                    super::arrangement::bounds_or_leading_buffer_contains(bounds, pointer)
                        && region_edit_mode(region, viewport, bounds, f32::from(pointer.x))
                            .is_some()
                })
            }));
    let entity = cx.entity();
    let rail = super::timeline_strip::loop_surface(active_theme)
        .flex()
        .child(
            div()
                .id("arrangement-loop-rail")
                .debug_selector(|| "arrangement-loop-rail".to_owned())
                .relative()
                .h_full()
                .flex_1()
                .min_w_0()
                .cursor(view.interaction.loop_rail_cursor)
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |view, event: &MouseDownEvent, window, cx| {
                        let x = f32::from(event.position.x);
                        if view.loop_rail_hover_allowed()
                            && view.interaction.loop_rail_gesture.is_none()
                            && let Some(bounds) = view.interaction.loop_rail_bounds
                            && let Some(region) = shown_region
                            && region_edit_mode(region, viewport, bounds, x).is_some()
                        {
                            cx.stop_propagation();
                            view.open_scope_bar_menu(event.position, window, cx);
                        }
                    }),
                )
                .on_hover(cx.listener(move |view, hovered: &bool, window, cx| {
                    if *hovered {
                        if let Some(bounds) = view.interaction.loop_rail_bounds
                            && view.update_loop_rail_hover_at(
                                window.mouse_position(),
                                viewport,
                                bounds,
                                !window.is_pointer_dragging(),
                            )
                        {
                            cx.notify();
                        }
                        return;
                    }
                    let in_leading_buffer = view.interaction.loop_rail_bounds.is_some_and(|bounds| {
                        !bounds.contains(&window.mouse_position())
                            && super::arrangement::bounds_or_leading_buffer_contains(
                                bounds,
                                window.mouse_position(),
                            )
                    });
                    if !in_leading_buffer && view.clear_loop_rail_hover() {
                        cx.notify();
                    }
                }))
                .tooltip(|_, cx| {
                    cx.new(|_| super::transport::MiniTooltip { kind: crate::tooltips::Kind::control("scope bar"),
                        description: shortcut!("click to select · double-click or ", cmd, "-click toggles loop · ←/→ move by grid · ↑/↓ move by length · drag to set or move · right-click to follow · [/] sets start/end · shift-click selects time · shift-drag steps scope length · ", cmd, "-drag is free").into(),
                    })
                    .into()
                })
                .child(loop_grid_layer(active_theme, grid, viewport, window.scale_factor()))
                .children(shown_region.and_then(|region| {
                    loop_region_bar(
                        active_theme,
                        region,
                        viewport,
                        &state.project,
                        bar_hovered,
                        view.interaction.scope_follow.enabled(),
                        view.interaction.scope_selected,
                    )
                }))
                .children(view.arrangement_focus_tints().iter().filter_map(|tint| {
                    let start = tint.start_frame.max(viewport.start);
                    let end = tint.end_frame.min(viewport.end()?);
                    if end <= start {
                        return None;
                    }
                    Some(
                        div()
                            .debug_selector(|| "scene-filter-line".into())
                            .absolute()
                            .bottom_0()
                            .left(relative((start - viewport.start) as f32 / viewport.length as f32))
                            .w(relative((end - start) as f32 / viewport.length as f32))
                            .h(px(4.0))
                            .bg(rgb(theme::element_colors(active_theme, tint.color).accent)),
                    )
                }))
                .child(
                    canvas(
                        |_, _, _| (),
                        move |bounds, _, window, cx| {
                            entity.update(cx, |view, _| {
                                view.interaction.loop_rail_bounds = Some(bounds);
                                if view.interaction.loop_rail_gesture.is_none() && !bar_hovered {
                                    view.interaction.loop_rail_hovered = false;
                                }
                            });
                            let down_entity = entity.clone();
                            let current_region = current_region;
                            window.on_mouse_event(
                                move |event: &MouseDownEvent, phase, window, cx| {
                                    if !phase.capture()
                                        || event.button != MouseButton::Left
                                        || !super::arrangement::bounds_or_leading_buffer_contains(
                                            bounds,
                                            event.position,
                                        )
                                    {
                                        return;
                                    }
                                    let started = down_entity.update(cx, |view, cx| {
                                        if view.tracks.name.is_editing() || view.interaction.clip_name_edit.is_some()
                                            || view.project_tempo_editing(cx) || view.gain_numeric_editing(cx)
                                            || view.clip_numeric_editing(cx) { return false; }
                                        let started = view.begin_loop_rail_gesture(
                                            bounds,
                                            event.position,
                                            event.modifiers,
                                            viewport,
                                            current_region,
                                        );
                                        if started { view.focus.focus(window); }
                                        started
                                    });
                                    if started {
                                        cx.stop_propagation();
                                        window.refresh();
                                    }
                                },
                            );
                            let move_entity = entity.clone();
                            let move_bounds = bounds;
                            window.on_mouse_event(
                                move |event: &MouseMoveEvent, phase, window, cx| {
                                    if !phase.capture() {
                                        return;
                                    }
                                    if event.pressed_button != Some(MouseButton::Left) {
                                        let hover = move_entity.update(cx, |view, _| {
                                            let cancelled = view.cancel_loop_rail_gesture();
                                            let hover_changed = view.update_loop_rail_hover_at(
                                                event.position,
                                                viewport,
                                                move_bounds,
                                                event.pressed_button.is_none()
                                                    && !window.is_pointer_dragging(),
                                            );
                                            cancelled || hover_changed
                                        });
                                        if hover {
                                            window.refresh();
                                        }
                                        return;
                                    }
                                    let (owned, changed) = move_entity.update(cx, |view, _| {
                                        let owned = view.interaction.loop_rail_gesture.is_some();
                                        let changed = if view.focus.is_focused(window) {
                                            view.update_loop_rail_gesture(event.position, event.modifiers)
                                        } else {
                                            view.cancel_loop_rail_gesture()
                                        };
                                        (owned, changed)
                                    });
                                    if owned {
                                        cx.stop_propagation();
                                    }
                                    if changed {
                                        window.refresh();
                                    }
                                },
                            );
                            let up_entity = entity.clone();
                            window.on_mouse_event(
                                move |event: &MouseUpEvent, phase, window, cx| {
                                    if !phase.capture() || event.button != MouseButton::Left {
                                        return;
                                    }
                                    let finished = up_entity.update(cx, |view, _| {
                                        let finished = if !view.focus.is_focused(window) {
                                            view.cancel_loop_rail_gesture()
                                        } else {
                                            view.finish_loop_rail_gesture(event)
                                        };
                                        if finished {
                                            view.update_loop_rail_hover_at(
                                                event.position,
                                                viewport,
                                                bounds,
                                                true,
                                            );
                                        }
                                        finished
                                    });
                                    if finished {
                                        cx.stop_propagation();
                                        window.refresh();
                                    }
                                },
                            );
                        },
                    )
                    .absolute()
                    .inset_0(),
                ),
        )
        .child(div().w(px(view.track_header_width())).h_full());
    #[cfg(feature = "ui-test-support")]
    let rail = rail.debug_selector(|| "arrangement-loop-rail-row".into());
    rail
}

fn snap_frame(
    view: &EditorView,
    project: &hex_project::Project,
    frame: u64,
    viewport: Viewport,
    width: f32,
    free: bool,
) -> Option<u64> {
    if free {
        return Some(frame);
    }
    view.timeline_nav
        .snap_grid
        .snap_frame(project, frame, viewport, width)
}

fn loop_grid_layer(
    active_theme: theme::ActiveTheme,
    lines: &[GridLine],
    viewport: Viewport,
    scale: f32,
) -> Div {
    let lines = if viewport.length == 0 {
        Vec::new()
    } else {
        lines
            .iter()
            .filter_map(|line| {
                let offset = line.frame.checked_sub(viewport.start)?;
                if offset > viewport.length {
                    return None;
                }
                let style =
                    theme::grid_line_style(active_theme, line.emphasis, line.meter_marker, scale);
                Some(
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .left(relative((offset as f64 / viewport.length as f64) as f32))
                        .w(px(style.width))
                        .bg(style.color),
                )
            })
            .collect()
    };
    div().absolute().inset_0().children(lines)
}

fn loop_region_bar(
    active_theme: theme::ActiveTheme,
    region: LoopRegion,
    viewport: Viewport,
    project: &hex_project::Project,
    hovered: bool,
    following: bool,
    selected: bool,
) -> Option<Div> {
    let viewport_end = viewport.end()?;
    if viewport.length == 0 {
        return None;
    }
    let start = region.start().max(viewport.start);
    let end = region.end().min(viewport_end);
    if start > end {
        return None;
    }
    let raw_start =
        ((i128::from(region.start()) - i128::from(viewport.start)) as f64) / viewport.length as f64;
    let raw_end =
        ((i128::from(region.end()) - i128::from(viewport.start)) as f64) / viewport.length as f64;
    let start_visible = region.start() >= viewport.start && region.start() < viewport_end;
    Some(
        super::timeline_strip::loop_range(
            active_theme,
            raw_start,
            raw_end,
            region.enabled(),
            hovered || selected,
            super::timeline_strip::ScopeMarkers::Arrangement,
        )?
        .debug_selector(|| "loop-rail-range".into())
        .when(following, |bar| {
            let mut fill = rgb(active_theme.color(theme::PaletteRole::Secondary));
            if hovered || selected {
                let mut highlight = rgb(active_theme.color(theme::PaletteRole::Text));
                highlight.a = 0.28;
                fill = fill.blend(highlight);
            }
            bar.bg(fill).overflow_hidden().when(start_visible, |bar| {
                bar.child(
                    div()
                        .debug_selector(|| "scope-follow-play".into())
                        .absolute()
                        .left(px(1.0))
                        .top_0()
                        .size(px(9.0))
                        .child(
                            gpui::svg()
                                .path("icons/transport/play.svg")
                                .size_full()
                                .text_color(
                                    rgb(active_theme.color(theme::PaletteRole::Background)),
                                ),
                        ),
                )
            })
        })
        .children(selected.then(|| {
            div()
                .debug_selector(|| "scope-bar-selection".into())
                .absolute()
                .inset_0()
                .border_1()
                .border_color(rgb(active_theme.color(theme::PaletteRole::Text)))
        }))
        .children(
            (start_visible && binary_duration(project, region)).then(|| {
                div()
                    .debug_selector(|| "loop-binary-length-marker".into())
                    .absolute()
                    .left(px(if following { 11.0 } else { 4.0 }))
                    .top_0()
                    .size(px(5.0))
                    .rounded_full()
                    .bg(rgb(theme::color_in(
                        active_theme,
                        theme::PaletteRole::Background,
                    )))
            }),
        ),
    )
}

pub(super) fn cancel_stale(
    view: &mut EditorView,
    generation: u64,
    revision: u64,
    loop_region: Option<LoopRegion>,
) -> bool {
    if loop_region.is_none() {
        view.clear_scope_selection();
    }
    if view.interaction.loop_rail_gesture.is_some_and(|gesture| {
        gesture.generation != generation
            || gesture.revision != revision
            || gesture.loop_region != loop_region
    }) {
        return view.cancel_loop_rail_gesture();
    }
    false
}

#[cfg(all(test, feature = "ui-test-support"))]
#[path = "loop_bar_ui_tests.rs"]
mod loop_bar_ui_tests;

#[cfg(all(test, feature = "ui-test-support"))]
#[path = "loop_rail/pending_ui_tests.rs"]
mod pending_ui_tests;
