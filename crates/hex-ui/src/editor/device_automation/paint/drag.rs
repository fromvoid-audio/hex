//! Active drag, curve-tension, marquee, transform-box, and snap motion for device automation.
use super::super::*;
use super::geometry::{point_position, pointer_beat, pointer_value};

impl EditorView {
    pub(super) fn move_device_automation_transform(&mut self, pos: [f32; 2], free: bool) {
        if !pos[0].is_finite() || !pos[1].is_finite() {
            return;
        }
        let Some(state) = &self.state else {
            return;
        };
        let Some(target) = self
            .tracks
            .automation_view
            .devices
            .transform_draft
            .as_ref()
            .map(|draft| draft.target)
        else {
            return;
        };
        let Some(entry) = self.tracks.automation_view.devices.entry(target).cloned() else {
            return;
        };
        let grid = self.timeline_nav.snap_grid.with_platform_modifier(free);
        let Some(draft) = self.tracks.automation_view.devices.transform_draft.as_mut() else {
            return;
        };
        if draft.revision != state.revision
            || draft
                .target
                .identity_current(&state.project, self.project_generation)
                .is_none()
        {
            let orig_range = draft.original_range();
            self.tracks.automation_view.devices.transform_draft = None;
            self.tracks.automation_view.devices.range = Some(orig_range);
            return;
        }
        if draft.handle.is_horizontal() {
            let clamped_x = pos[0].clamp(draft.rect[0], draft.rect[0] + draft.rect[2]);
            if let Some(beat) =
                pointer_beat(&state.project, grid, draft.viewport, draft.rect, clamped_x)
            {
                draft.update_horizontal(beat);
            }
        } else {
            draft.update_vertical(pos[1], &entry);
        }
        let active_range = draft.active_range;
        let points_snapshot = draft.points.clone();
        self.tracks.automation_view.devices.range = Some(active_range);
        self.tracks.automation_view.devices.selected = active_range.selection(&points_snapshot);
    }

    pub(super) fn move_device_automation_curve(&mut self, y: f32, fine: bool) {
        if !y.is_finite() {
            return;
        }
        let Some(state) = &self.state else {
            return;
        };
        let Some(draft) = self.tracks.automation_view.devices.curve_draft.as_mut() else {
            return;
        };
        if draft.revision != state.revision
            || draft
                .target
                .identity_current(&state.project, self.project_generation)
                .is_none()
        {
            self.tracks.automation_view.devices.curve_draft = None;
            return;
        }
        let delta_up = draft.origin_y - y;
        let next_millis = if delta_up.abs() < 2.0 {
            draft.initial_tension_millis
        } else {
            let effective_up = delta_up.signum() * (delta_up.abs() - 2.0);
            let effective_span = draft
                .segment_dy
                .abs()
                .max(draft.lane_height.max(60.0) * 0.75);
            let base_millis_per_px = (2_000.0
                / (hex_project::CurveTension::MAX_BOW as f32 * effective_span))
                .clamp(8.0, 20.0);
            let millis_per_px = if fine {
                base_millis_per_px * 0.25
            } else {
                base_millis_per_px
            };
            let delta = (effective_up * draft.direction * millis_per_px).round() as i32;
            let raw = (i32::from(draft.initial_tension_millis) + delta).clamp(
                i32::from(hex_project::CurveTension::MIN_MILLIS),
                i32::from(hex_project::CurveTension::MAX_MILLIS),
            ) as i16;
            if raw.abs() <= 12 { 0 } else { raw }
        };
        let outgoing = if next_millis == 0 {
            AutomationInterpolation::Linear
        } else if let Ok(tension) = hex_project::CurveTension::from_millis(next_millis) {
            AutomationInterpolation::Curve(tension)
        } else {
            return;
        };
        if let Some(point) = draft.points.get_mut(draft.segment_index) {
            point.outgoing = outgoing;
        }
    }

    pub(super) fn move_device_automation_marquee(&mut self, [x, y]: [f32; 2], free: bool) {
        let Some(state) = &self.state else {
            return;
        };
        let lanes = &mut self.tracks.automation_view.devices;
        let Some(marquee) = lanes.marquee.as_ref() else {
            return;
        };
        if marquee.revision != state.revision {
            return;
        }
        let grid = self.timeline_nav.snap_grid.with_platform_modifier(free);
        let Some(current) = pointer_beat(
            &state.project,
            grid,
            marquee.viewport,
            marquee.rect,
            x.clamp(marquee.rect[0], marquee.rect[0] + marquee.rect[2]),
        ) else {
            return;
        };
        let range = RangeSelection {
            target: marquee.target,
            start: marquee.anchor.min(current),
            end: marquee.anchor.max(current),
        };
        let cursor_frame = state.project.tempo_map().beat_to_frame(range.start).ok();
        let multi = lanes.group.select(
            group::Lane::Device(marquee.target),
            marquee.rect[1] + marquee.rect[3] * 0.5,
            y,
            range.start,
            range.end,
        );
        lanes.range = (!multi).then_some(range);
        lanes.selected = lanes
            .range
            .and_then(|r| r.selection(lanes.points_ref(&state.project, r.target)));
        if let Some(frame) = cursor_frame {
            self.place_automation_edit_cursor(frame);
        }
    }

    /// Enters vertical value-snap mode while a device automation point drag is active.
    pub(in crate::editor) fn begin_device_automation_snap(&mut self, pos: [f32; 2]) -> bool {
        let Some(draft) = self.tracks.automation_view.devices.draft.as_mut() else {
            return false;
        };
        if draft.snap.is_some() {
            return true;
        }
        let cursor = if pos.iter().all(|v| v.is_finite()) {
            pos
        } else {
            draft.origin
        };
        draft.snap = Some(SnapState {
            locked_beat: draft.point.beat,
            cursor,
            target: None,
        });
        draft.snap_release_pos = None;
        self.move_device_automation_pointer(cursor, false);
        true
    }

    /// Exits vertical value-snap mode while preserving the snapped position until further drag motion.
    pub(in crate::editor) fn end_device_automation_snap(&mut self, pos: [f32; 2]) -> bool {
        let Some(draft) = self.tracks.automation_view.devices.draft.as_mut() else {
            return false;
        };
        let Some(snap) = draft.snap.take() else {
            return false;
        };
        draft.snap_release_pos = Some(if pos.iter().all(|v| v.is_finite()) {
            pos
        } else {
            snap.cursor
        });
        true
    }

    /// Moves the pressed point to the pointer and the rest of its group by the
    /// same beat/value delta. Two points may meet at a beat in their original
    /// order. A third point or a move before beat zero keeps the last preview.
    pub(super) fn move_device_automation_pointer(&mut self, pos: [f32; 2], free: bool) {
        let Some(draft) = self.tracks.automation_view.devices.draft.as_ref() else {
            return;
        };
        let Some(state) = &self.state else {
            return;
        };
        if draft.revision != state.revision
            || draft
                .target
                .identity_current(&state.project, self.project_generation)
                .is_none()
        {
            self.tracks.automation_view.devices.draft = None;
            return;
        }
        let Some(entry) = self
            .tracks
            .automation_view
            .devices
            .entry(draft.target)
            .cloned()
        else {
            return;
        };
        let point = if let Some(mut snap) = draft.snap {
            if pos.iter().all(|value| value.is_finite()) {
                snap.cursor = pos;
            }
            let hovered = draft
                .rest
                .iter()
                .filter_map(|&(_, other)| {
                    let other_pos =
                        point_position(&state.project, &entry, draft.viewport, draft.rect, &other)?;
                    let dx = other_pos[0] - snap.cursor[0];
                    let dy = other_pos[1] - snap.cursor[1];
                    let dist_sq = dx * dx + dy * dy;
                    (dist_sq <= SNAP_HOVER_RADIUS * SNAP_HOVER_RADIUS)
                        .then_some((other, other_pos, dist_sq))
                })
                .min_by(|a, b| a.2.total_cmp(&b.2))
                .map(|(point, position, _)| SnapTarget { point, position });
            snap.target = hovered;
            let outgoing = draft.initial.outgoing;
            if let Some(draft) = &mut self.tracks.automation_view.devices.draft {
                draft.snap = Some(snap);
            }
            let Some(hovered) = hovered else {
                return;
            };
            AutomationPoint {
                beat: snap.locked_beat,
                value: hovered.point.value,
                outgoing,
            }
        } else {
            if let Some(release_pos) = draft.snap_release_pos {
                if !pos.iter().all(|value| value.is_finite())
                    || (pos[0] - release_pos[0]).hypot(pos[1] - release_pos[1]) <= 2.0
                {
                    return;
                }
                if let Some(draft) = &mut self.tracks.automation_view.devices.draft {
                    draft.snap_release_pos = None;
                }
            }
            let Some(draft) = self.tracks.automation_view.devices.draft.as_ref() else {
                return;
            };
            let Some(mut point) = pointer_value(
                &state.project,
                &entry,
                self.timeline_nav.snap_grid.with_platform_modifier(free),
                draft.viewport,
                draft.rect,
                pos,
            ) else {
                return;
            };
            if (pos[0] - draft.origin[0]).abs() < 2.0 {
                point.beat = draft.initial.beat;
            }
            if (pos[1] - draft.origin[1]).abs() < 2.0 {
                point.value = draft.initial.value;
            }
            point.outgoing = draft.initial.outgoing;
            point
        };
        let Some(draft) = self.tracks.automation_view.devices.draft.as_ref() else {
            return;
        };
        let beat_delta = i128::from(point.beat.raw()) - i128::from(draft.initial.beat.raw());
        let display_delta = entry.display_position(point.value.get())
            - entry.display_position(draft.initial.value.get());
        let mut candidate = Vec::with_capacity(draft.points.len());
        candidate.extend(
            draft
                .rest
                .iter()
                .map(|&(index, point)| (index, point, false)),
        );
        for &(index, original) in &draft.group {
            if index == draft.grabbed {
                candidate.push((index, point, true));
                continue;
            }
            let Some(beat) = u64::try_from(i128::from(original.beat.raw()) + beat_delta)
                .ok()
                .map(BeatTime::from_raw)
            else {
                return;
            };
            let value = if display_delta == 0.0 {
                original.value
            } else {
                let moved_display =
                    (entry.display_position(original.value.get()) + display_delta).clamp(0.0, 1.0);
                let Some(value) = entry
                    .canonical_from_display(moved_display)
                    .and_then(|value| entry.quantize(value))
                    .and_then(|value| AutomationValue::new(value).ok())
                else {
                    return;
                };
                value
            };
            candidate.push((
                index,
                AutomationPoint {
                    beat,
                    value,
                    outgoing: original.outgoing,
                },
                true,
            ));
        }
        candidate.sort_unstable_by_key(|(index, point, _)| (point.beat, *index));
        if candidate
            .windows(3)
            .any(|run| run[0].1.beat == run[2].1.beat)
        {
            return;
        }
        let points: Vec<_> = candidate.iter().map(|(_, point, _)| *point).collect();
        let keys = candidate
            .iter()
            .enumerate()
            .filter(|(_, (_, _, moved))| *moved)
            .map(|(index, _)| PointKey::at(&points, index))
            .collect();
        let target = draft.target;
        if let Some(draft) = &mut self.tracks.automation_view.devices.draft {
            draft.points = points;
            draft.point = point;
        }
        self.tracks.automation_view.devices.selected = Selection::new(target, keys);
    }
}
