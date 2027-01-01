//! Pointer hit-testing, capture, and lane option menu handlers for device automation.
use super::super::*;
use super::geometry::{curve_insertion, curve_segment_hit, node_hit, pointer_beat};
use super::recorded_spans;
use crate::editor::viewport::Viewport;
use gpui::{MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point};

impl EditorView {
    pub(super) fn open_lane_options(
        &mut self,
        target: Target,
        position: Point<Pixels>,
        main: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut actions = Vec::new();
        let lanes = &self.tracks.automation_view.devices;
        if let Some(state) = &self.state
            && recorded_spans(&state.project, target).is_empty()
            && lanes
                .selected
                .as_ref()
                .is_some_and(|selected| selected.target == target)
            && lanes
                .entry(target)
                .is_some_and(|entry| !entry.is_discrete())
        {
            if let Some(range) = lanes.range.filter(|range| range.target == target)
                && !lanes.pointer_active()
                && lanes.pending.is_none()
                && lanes.read_pending.is_none()
            {
                let points = lanes.points_ref(&state.project, target);
                if hex_session::capture_automation::can_simplify(&points[range.indices(points)]) {
                    actions.push((
                        "simplify",
                        Action::Simplify {
                            range,
                            revision: state.revision,
                        },
                    ));
                }
            }
            actions.push((
                "curve node",
                Action::Shape(target, AutomationInterpolation::Linear),
            ));
            if let Ok(ease_in) = hex_project::CurveTension::from_millis(600) {
                actions.push((
                    "ease-in curve",
                    Action::Shape(target, AutomationInterpolation::Curve(ease_in)),
                ));
            }
            if let Ok(ease_out) = hex_project::CurveTension::from_millis(-600) {
                actions.push((
                    "ease-out curve",
                    Action::Shape(target, AutomationInterpolation::Curve(ease_out)),
                ));
            }
            actions.push((
                "step node",
                Action::Shape(target, AutomationInterpolation::Step),
            ));
        }
        actions.extend(self.device_automation_read_action(target));
        if !main
            && self.device_panel.owner.and_then(|owner| {
                self.state
                    .as_ref()
                    .and_then(|state| lane_owner(&state.project, owner))
            }) == Some(target.owner)
            && let Some(entry) = self.tracks.automation_view.devices.entry(target)
            && matches!(entry.metadata, EntryMetadata::HostGain)
        {
            actions.extend(self.native_automation_arm_action(entry));
        }
        actions.push(("clear automation", Action::Clear(target)));
        actions.push((
            if main { "hide preview" } else { "hide lane" },
            if main {
                Action::HidePreview(target)
            } else {
                Action::Hide(target)
            },
        ));
        self.open_automation_menu(position, actions, window, cx);
    }

    pub(super) fn begin_device_automation_pointer(
        &mut self,
        entry: &Entry,
        viewport: Viewport,
        rect: [f32; 4],
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let target = entry.target;
        let lanes = &self.tracks.automation_view.devices;
        if self.edit_pending()
            || lanes.pending.is_some()
            || lanes.group.pending.is_some()
            || lanes.draft.is_some()
            || lanes.curve_draft.is_some()
            || lanes.transform_draft.is_some()
            || lanes.marquee.is_some()
            || !self.arrangement_view_change_available(cx)
        {
            return false;
        }
        if self.begin_group_transform(
            group::Lane::Device(target),
            viewport,
            rect,
            event,
            window,
            cx,
        ) {
            return true;
        }
        let lanes = &self.tracks.automation_view.devices;
        let Some(state) = self.state.as_ref() else {
            return false;
        };
        if target
            .current(&state.project, self.project_generation)
            .is_none()
        {
            return false;
        }
        if target
            .lane(&state.project)
            .is_some_and(|lane| !lane.touch.is_empty())
        {
            self.error = Some("clear recorded automation before editing this lane".into());
            cx.notify();
            return false;
        }
        let points = lanes.points_ref(&state.project, target);
        let pos = [f32::from(event.position.x), f32::from(event.position.y)];
        let revision = state.revision;
        let previous = lanes.selected.clone();
        let previous_range = lanes.range;
        let grid = self
            .timeline_nav
            .snap_grid
            .with_platform_modifier(event.modifiers.secondary());
        let transform_hit = if !entry.is_discrete()
            && !event.modifiers.alt
            && let Some(range) = lanes
                .range
                .filter(|range| range.target == target && range.end > range.start)
            && let (Ok(start_f), Ok(end_f)) = (
                state.project.tempo_map().beat_to_frame(range.start),
                state.project.tempo_map().beat_to_frame(range.end),
            ) {
            let x_of = |frame: u64| {
                rect[0]
                    + ((frame as f64 - viewport.start as f64) / viewport.length.max(1) as f64)
                        as f32
                        * rect[2]
            };
            transform_box::BoxGeometry::resting(x_of(start_f), x_of(end_f), rect)
                .and_then(|geom| geom.hit_test(pos, rect))
                .map(|handle| (range, handle))
        } else {
            None
        };
        if let Some((range, handle)) = transform_hit {
            let Some(draft) =
                transform_box::TransformDraft::begin(transform_box::TransformDraftStart {
                    target,
                    revision,
                    handle,
                    range,
                    entry,
                    points,
                    origin: pos,
                    viewport,
                    rect,
                })
            else {
                return false;
            };
            if !self.capture_device_automation_pointer(target, handle.cursor(), window, cx) {
                return false;
            }
            self.tracks.automation_view.devices.transform_draft = Some(draft);
            self.tracks.gain_lane.clear_selection();
            self.focus.focus(window);
            cx.notify();
            return true;
        }
        let hit = node_hit(&state.project, entry, points, viewport, rect, pos);
        if let Some(grabbed) = hit {
            if event.click_count == 2
                && !event.modifiers.shift
                && !event.modifiers.secondary()
                && !event.modifiers.alt
            {
                let mut next = points.to_vec();
                next.remove(grabbed);
                self.tracks.automation_view.devices.group.span = None;
                self.tracks.automation_view.devices.range = None;
                self.tracks.automation_view.devices.selected = None;
                self.commit_device_automation(target, next, cx);
                self.tracks.gain_lane.clear_selection();
                self.focus.focus(window);
                cx.notify();
                return true;
            }
            let hit = points[grabbed];
            let initial_key = PointKey::at(points, grabbed);
            // Pressing a selected point (or Shift) moves the whole selection.
            let mut keys = previous
                .as_ref()
                .filter(|selected| selected.target == target)
                .map(|selected| selected.keys.clone())
                .unwrap_or_default();
            if !event.modifiers.shift && !keys.contains(&initial_key) {
                keys.clear();
            }
            keys.push(initial_key);
            let Some(selection) = Selection::new(target, keys) else {
                return false;
            };
            let (group, rest) =
                points.iter().copied().enumerate().partition(|(index, _)| {
                    selection.contains(target, PointKey::at(points, *index))
                });
            let collapse = !event.modifiers.shift && selection.keys.len() > 1;
            let points = points.to_vec();
            if !self.capture_device_automation_pointer(target, gpui::CursorStyle::Arrow, window, cx)
            {
                return false;
            }
            self.tracks.automation_view.devices.group.span = None;
            self.tracks.automation_view.devices.range = None;
            self.tracks.automation_view.devices.selected = Some(selection);
            self.tracks.automation_view.devices.draft = Some(Draft {
                target,
                revision,
                points,
                group,
                rest,
                grabbed,
                initial_key,
                collapse,
                initial: hit,
                point: hit,
                viewport,
                rect,
                origin: pos,
                snap: None,
                snap_release_pos: None,
            });
        } else if event.modifiers.alt
            && let Some((segment_index, _)) =
                curve_segment_hit(&state.project, entry, points, viewport, rect, pos)
        {
            let initial_points = points.to_vec();
            if event.click_count == 2 {
                if initial_points[segment_index].outgoing != AutomationInterpolation::Linear {
                    let mut next = initial_points;
                    next[segment_index].outgoing = AutomationInterpolation::Linear;
                    self.commit_device_automation(target, next, cx);
                }
            } else {
                let start_val = initial_points[segment_index].value.get();
                let end_val = initial_points[segment_index + 1].value.get();
                let direction = if end_val > start_val { -1.0 } else { 1.0 };
                let plot_height = (rect[3] - 8.0).max(1.0);
                let segment_dy = (entry.display_position(end_val)
                    - entry.display_position(start_val))
                    * plot_height;
                let initial_tension_millis = initial_points[segment_index]
                    .outgoing
                    .curve_tension_millis();
                if !self.capture_device_automation_pointer(
                    target,
                    gpui::CursorStyle::ResizeUpDown,
                    window,
                    cx,
                ) {
                    return false;
                }
                self.tracks.automation_view.devices.group.span = None;
                self.tracks.automation_view.devices.range = None;
                self.tracks.automation_view.devices.curve_draft = Some(CurveDraft {
                    target,
                    revision,
                    segment_index,
                    points: initial_points.clone(),
                    initial_points,
                    initial_tension_millis,
                    direction,
                    origin_y: pos[1],
                    segment_dy,
                    lane_height: (rect[3] - 8.0).max(40.0),
                });
            }
        } else if let Some(mut value) =
            curve_insertion(&state.project, entry, points, grid, viewport, rect, pos)
        {
            if points.len() == hex_project::MAX_DEVICE_AUTOMATION_POINTS_PER_LANE {
                return false;
            }
            let step_mode = self.tracks.automation_view.step_mode && !entry.is_discrete();
            if step_mode {
                value.outgoing = AutomationInterpolation::Step;
            }
            let index = points.partition_point(|point| point.beat < value.beat);
            let mut points = points.to_vec();
            if !entry.is_discrete()
                && let Some(prev_idx) = index.checked_sub(1)
                && points[prev_idx].beat < value.beat
            {
                if step_mode {
                    points[prev_idx].outgoing = AutomationInterpolation::Step;
                } else if points[prev_idx].outgoing == AutomationInterpolation::Step {
                    points[prev_idx].outgoing = AutomationInterpolation::Linear;
                }
            }
            points.insert(index, value);
            let initial_key = PointKey::at(&points, index);
            let rest = points
                .iter()
                .copied()
                .enumerate()
                .filter(|(other, _)| *other != index)
                .collect();
            if !self.capture_device_automation_pointer(target, gpui::CursorStyle::Arrow, window, cx)
            {
                return false;
            }
            self.tracks.automation_view.devices.group.span = None;
            self.tracks.automation_view.devices.range = None;
            self.tracks.automation_view.devices.selected =
                Some(Selection::one(target, initial_key));
            self.tracks.automation_view.devices.draft = Some(Draft {
                target,
                revision,
                points,
                group: vec![(index, value)],
                rest,
                grabbed: index,
                initial_key,
                collapse: false,
                initial: value,
                point: value,
                viewport,
                rect,
                origin: pos,
                snap: None,
                snap_release_pos: None,
            });
        } else {
            let Some(beat) = pointer_beat(&state.project, grid, viewport, rect, pos[0]) else {
                return false;
            };
            let cursor_frame = state.project.tempo_map().beat_to_frame(beat).ok();
            let base_cursor = self.interaction.edit_cursor;
            if !self.capture_device_automation_pointer(target, gpui::CursorStyle::Arrow, window, cx)
            {
                return false;
            }
            self.tracks.automation_view.devices.selected = None;
            self.tracks.automation_view.devices.range = Some(RangeSelection {
                target,
                start: beat,
                end: beat,
            });
            self.tracks.automation_view.devices.marquee = Some(MarqueeDraft {
                target,
                revision,
                anchor: beat,
                base: previous,
                base_range: previous_range,
                base_span: self.tracks.automation_view.devices.group.span.take(),
                base_cursor,
                viewport,
                rect,
            });
            if let Some(frame) = cursor_frame {
                self.place_automation_edit_cursor(frame);
            }
        }
        self.tracks.gain_lane.clear_selection();
        self.focus.focus(window);
        cx.notify();
        true
    }

    fn capture_device_automation_pointer(
        &mut self,
        target: Target,
        cursor: gpui::CursorStyle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let owner = cx.entity().downgrade();
        let cancelled = owner.clone();
        window.capture_pointer(
            cx.entity_id(),
            MouseButton::Left,
            cursor,
            move |event, _window, cx| {
                let moved = event.downcast_ref::<MouseMoveEvent>();
                let released = event
                    .downcast_ref::<MouseUpEvent>()
                    .filter(|event| event.button == MouseButton::Left);
                let Some(position) = moved
                    .map(|event| event.position)
                    .or_else(|| released.map(|event| event.position))
                else {
                    return;
                };
                let free = moved
                    .map(|event| event.modifiers.secondary())
                    .or_else(|| released.map(|event| event.modifiers.secondary()))
                    .unwrap_or(false);
                let fine = moved
                    .map(|event| event.modifiers.shift)
                    .or_else(|| released.map(|event| event.modifiers.shift))
                    .unwrap_or(false);
                let _ = owner.update(cx, |view, cx| {
                    if view.device_automation_pointer(
                        target,
                        [f32::from(position.x), f32::from(position.y)],
                        free,
                        fine,
                        released.is_some(),
                        cx,
                    ) {
                        if released.is_none()
                            && view.tracks.automation_view.devices.point_draft_active()
                        {
                            view.audition_automation_drag(target);
                        }
                        cx.notify();
                    }
                });
            },
            move |window, cx| {
                let _ = cancelled.update(cx, |view, cx| {
                    let lanes = &mut view.tracks.automation_view.devices;
                    let mut changed = false;
                    if lanes
                        .draft
                        .as_ref()
                        .is_some_and(|draft| draft.target == target)
                    {
                        lanes.draft = None;
                        changed = true;
                    }
                    if lanes
                        .curve_draft
                        .as_ref()
                        .is_some_and(|draft| draft.target == target)
                    {
                        lanes.curve_draft = None;
                        changed = true;
                    }
                    if lanes
                        .transform_draft
                        .as_ref()
                        .is_some_and(|draft| draft.target == target)
                        && let Some(draft) = lanes.transform_draft.take()
                    {
                        lanes.range = Some(draft.original_range());
                        changed = true;
                    }
                    if lanes
                        .marquee
                        .as_ref()
                        .is_some_and(|marquee| marquee.target == target)
                        && let Some(marquee) = lanes.marquee.take()
                    {
                        lanes.selected = marquee.base;
                        lanes.range = marquee.base_range;
                        lanes.group.span = marquee.base_span;
                        view.interaction.edit_cursor = marquee.base_cursor;
                        changed = true;
                    }
                    if changed {
                        cx.notify();
                        window.refresh();
                    }
                });
            },
            cx,
        )
    }

    fn audition_automation_drag(&mut self, target: Target) {
        let held = self.state.as_ref().and_then(|state| {
            if !self
                .audio_status()?
                .playing
                .load(std::sync::atomic::Ordering::Acquire)
            {
                return None;
            }
            let lanes = &self.tracks.automation_view.devices;
            let points = lanes.points_ref(&state.project, target);
            target.identity_current(&state.project, self.project_generation)?;
            let accepted = target
                .lane(&state.project)
                .map_or(&[][..], |lane| lane.points.as_slice());
            if points == accepted
                || points.len() > hex_project::MAX_DEVICE_AUTOMATION_POINTS_PER_LANE
            {
                return None;
            }
            Some(hex_session::service::ArrangementAutomationAudition {
                context: hex_engine::AudioSourceContext {
                    project_generation: target.generation,
                    editor_revision: state.revision,
                },
                track: target.inside,
                device: target.device,
                target: target.kind,
                vst3_class: target.vst3_class,
                points: points.into(),
            })
        });
        self.tracks.automation_view.devices.audition_held = held.is_some();
        self.service.audition_arrangement_automation(held);
    }

    /// Routes one captured move/release to the held point, curve, transform-box,
    /// or marquee drag.
    fn device_automation_pointer(
        &mut self,
        target: Target,
        pos: [f32; 2],
        free: bool,
        fine: bool,
        released: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let lanes = &self.tracks.automation_view.devices;
        if lanes
            .transform_draft
            .as_ref()
            .is_some_and(|draft| draft.target == target)
        {
            self.move_device_automation_transform(pos, free);
            if released
                && let Some(draft) = self.tracks.automation_view.devices.transform_draft.take()
            {
                let range = draft.active_range;
                self.tracks.automation_view.devices.range = Some(range);
                if draft.points != draft.snapshot.initial_points() {
                    self.commit_automation_range(range, draft.points, cx);
                }
            }
            return true;
        }
        if lanes
            .curve_draft
            .as_ref()
            .is_some_and(|draft| draft.target == target)
        {
            self.move_device_automation_curve(pos[1], fine);
            if released
                && let Some(draft) = self.tracks.automation_view.devices.curve_draft.take()
                && draft.points != draft.initial_points
            {
                self.commit_device_automation(draft.target, draft.points, cx);
            }
            return true;
        }
        if lanes
            .marquee
            .as_ref()
            .is_some_and(|marquee| marquee.target == target)
        {
            self.move_device_automation_marquee(pos, free);
            if released {
                self.tracks.automation_view.devices.marquee = None;
            }
            return true;
        }
        if lanes
            .draft
            .as_ref()
            .is_none_or(|draft| draft.target != target)
        {
            return false;
        }
        self.move_device_automation_pointer(pos, free);
        if released && let Some(draft) = self.tracks.automation_view.devices.draft.take() {
            if draft.collapse && draft.point == draft.initial {
                self.tracks.automation_view.devices.selected =
                    Some(Selection::one(target, draft.initial_key));
            }
            self.commit_device_automation(draft.target, draft.points, cx);
        }
        true
    }
}
