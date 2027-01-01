//! Pointer gesture admission, snapping, dragging, and commit for the gain lane.
use super::*;

pub(super) fn node_hit(
    state: &ViewState,
    points: &[GainPoint],
    viewport: Viewport,
    rect: [f32; 4],
    pos: [f32; 2],
    selected: Option<BeatTime>,
) -> Option<(GainPoint, [f32; 2])> {
    points
        .iter()
        .filter_map(|point| {
            let frame = state.project.tempo_map().beat_to_frame(point.beat).ok()?;
            let x = rect[0] + viewport.fraction(frame)? * rect[2];
            let y = rect[1] + rect[3] * (1.0 - gain_display_position(point.gain));
            ((pos[0] - x).abs() <= 6.0 && (pos[1] - y).abs() <= 6.0).then_some((*point, [x, y]))
        })
        .min_by_key(|(point, _)| if Some(point.beat) == selected { 0 } else { 1 })
}

impl EditorView {
    pub(super) fn start_gain_pointer(
        &mut self,
        state: &ViewState,
        viewport: Viewport,
        rect: [f32; 4],
        event: &gpui::MouseDownEvent,
        inline: bool,
        cx: &Context<Self>,
    ) -> bool {
        let pos = [f32::from(event.position.x), f32::from(event.position.y)];
        let click_count = event.click_count;
        let modifiers = event.modifiers;
        let Some(track_id) = self.tracks.gain_lane.track else {
            return false;
        };
        let Some(track) = state.project.track(track_id) else {
            return false;
        };
        if rect
            .iter()
            .chain(pos.iter())
            .any(|value| !value.is_finite())
            || rect[2] <= 0.0
            || rect[3] <= 0.0
        {
            return false;
        }
        let free = modifiers.secondary();
        let selected = self.tracks.gain_lane.selected;
        let hit = node_hit(state, track.gain_envelope(), viewport, rect, pos, selected);
        if let Some((hit_point, _)) = hit {
            if click_count == 2 && !modifiers.shift && !modifiers.secondary() && !modifiers.alt {
                if !track.gain_lane().spans().is_empty() {
                    self.tracks.gain_lane.error = Some(
                        "recorded touch spans are read-only · clear lane before editing the base curve"
                            .into(),
                    );
                    return false;
                }
                if self.edit_pending()
                    || self.tracks.gain_lane.pending.is_some()
                    || self.persistence.opening_project
                    || self.persistence.close_prompt_open
                    || self.device_panel.gesture.snapshot().is_some()
                {
                    return false;
                }
                self.tracks.gain_lane.clear_selection();
                self.tracks.gain_lane.gain = None;
                self.tracks.gain_lane.error = None;
                self.gain_edit(GainLaneEdit::Remove(hit_point.beat), cx);
                return true;
            }
            if modifiers.shift || modifiers.secondary() {
                let mode = if modifiers.secondary() {
                    hex_widgets::MarqueeMode::Toggle
                } else {
                    hex_widgets::MarqueeMode::Add
                };
                let base = self.tracks.gain_lane.effective_selected();
                let next = mode.combine(&base, &[hit_point.beat]);
                let primary = if next.binary_search(&hit_point.beat).is_ok() {
                    Some(hit_point.beat)
                } else {
                    next.first().copied()
                };
                self.tracks.gain_lane.set_selection(next, primary);
                self.tracks.gain_lane.gain = None;
                self.tracks.gain_lane.error = None;
                return true;
            }
            let current_selected = self.tracks.gain_lane.effective_selected();
            if current_selected.len() > 1 && self.tracks.gain_lane.is_selected(hit_point.beat) {
                if !track.gain_lane().spans().is_empty() {
                    self.tracks.gain_lane.error = Some(
                        "recorded touch spans are read-only · clear lane before editing the base curve"
                            .into(),
                    );
                    return false;
                }
                if self.edit_pending()
                    || self.tracks.gain_lane.pending.is_some()
                    || self.persistence.opening_project
                    || self.persistence.close_prompt_open
                    || self.device_panel.gesture.snapshot().is_some()
                {
                    return false;
                }
                let mut group = Vec::new();
                let mut rest = Vec::new();
                for &pt in track.gain_envelope() {
                    if current_selected.binary_search(&pt.beat).is_ok() {
                        group.push(pt);
                    } else {
                        rest.push(pt);
                    }
                }
                self.tracks.gain_lane.group_draft = Some(GroupDraft {
                    generation: self.project_generation,
                    revision: state.revision,
                    track: track_id,
                    grabbed: hit_point,
                    group,
                    rest,
                    preview: track.gain_envelope().to_vec(),
                    selected_after: current_selected,
                    primary_after: hit_point.beat,
                    origin: pos,
                    viewport,
                    rect,
                    snap: None,
                    snap_release_pos: None,
                });
                self.tracks.gain_lane.gain = None;
                self.tracks.gain_lane.error = None;
                return true;
            }
            if !self.begin_gain_draft(Some(hit_point.beat), hit_point) {
                return false;
            }
            self.tracks
                .gain_lane
                .set_single_selection(Some(hit_point.beat));
            self.tracks.gain_lane.gain = None;
            if let Some(draft) = self.tracks.gain_lane.draft.as_mut() {
                draft.pointer = Some((pos, viewport, rect));
            }
            return true;
        }

        // Blank-space press: Shift/Cmd starts marquee immediately; plain press arms
        // a blank-click point draft that converts to a marquee once dragged past threshold.
        let Some(marquee) = hex_widgets::Marquee::new(pos) else {
            return false;
        };
        let mode = if modifiers.secondary() {
            hex_widgets::MarqueeMode::Toggle
        } else if modifiers.shift {
            hex_widgets::MarqueeMode::Add
        } else {
            hex_widgets::MarqueeMode::Replace
        };
        let explicit = modifiers.shift || modifiers.secondary();
        let base_selection = self.tracks.gain_lane.effective_selected();
        let base_primary = self.tracks.gain_lane.selected;
        if !explicit {
            let Some(beat) = pointer_beat(
                &state.project,
                self.timeline_nav.snap_grid.with_platform_modifier(free),
                viewport,
                rect,
                pos[0],
            ) else {
                return false;
            };
            let point = GainPoint {
                incoming_gain: None,
                beat,
                gain: pointer_gain(rect, pos[1]),
                outgoing: if self.tracks.automation_view.step_mode {
                    hex_project::GainInterpolation::Step
                } else {
                    hex_project::GainInterpolation::Linear
                },
            };
            if !self.begin_gain_draft(None, point) {
                return false;
            }
            self.tracks.gain_lane.set_single_selection(Some(point.beat));
            self.tracks.gain_lane.gain = None;
            if let Some(draft) = self.tracks.gain_lane.draft.as_mut() {
                draft.pointer = Some((pos, viewport, rect));
            }
        }
        self.tracks.gain_lane.marquee = Some(MarqueeDraft {
            generation: self.project_generation,
            revision: state.revision,
            track: track_id,
            viewport,
            rect,
            marquee,
            mode,
            base_selection,
            base_primary,
            inline,
            base_span: self.tracks.automation_view.devices.group.span.take(),
            explicit,
        });
        true
    }

    /// Enters vertical value-snap mode while dragging a track gain automation node or group.
    pub(in crate::editor) fn begin_gain_automation_snap(&mut self, pos: [f32; 2]) -> bool {
        if self.tracks.gain_lane.marquee.is_some() {
            return false;
        }
        if let Some(group_draft) = self.tracks.gain_lane.group_draft.as_mut() {
            if group_draft.snap.is_some() {
                return true;
            }
            let cursor = if pos.iter().all(|v| v.is_finite()) {
                pos
            } else {
                group_draft.origin
            };
            group_draft.snap = Some(GainSnapState {
                locked_beat: group_draft.primary_after,
                cursor,
                target: None,
            });
            group_draft.snap_release_pos = None;
            self.move_gain_pointer(cursor, false);
            return true;
        }
        if let Some(draft) = self.tracks.gain_lane.draft.as_mut()
            && let Some((origin, _, _)) = draft.pointer
        {
            if draft.snap.is_some() {
                return true;
            }
            let cursor = if pos.iter().all(|v| v.is_finite()) {
                pos
            } else {
                origin
            };
            draft.snap = Some(GainSnapState {
                locked_beat: draft.point.beat,
                cursor,
                target: None,
            });
            draft.snap_release_pos = None;
            self.move_gain_pointer(cursor, false);
            return true;
        }
        false
    }

    /// Exits vertical value-snap mode while preserving the snapped position until further drag motion.
    pub(in crate::editor) fn end_gain_automation_snap(&mut self, pos: [f32; 2]) -> bool {
        if let Some(group_draft) = self.tracks.gain_lane.group_draft.as_mut()
            && let Some(snap) = group_draft.snap.take()
        {
            group_draft.snap_release_pos = Some(if pos.iter().all(|v| v.is_finite()) {
                pos
            } else {
                snap.cursor
            });
            return true;
        }
        if let Some(draft) = self.tracks.gain_lane.draft.as_mut()
            && let Some(snap) = draft.snap.take()
        {
            draft.snap_release_pos = Some(if pos.iter().all(|v| v.is_finite()) {
                pos
            } else {
                snap.cursor
            });
            return true;
        }
        false
    }

    fn move_volume_range(&mut self, pos: [f32; 2], free: bool) -> bool {
        if !self.tracks.automation_view.enabled {
            return false;
        }
        let Some(m) = self.tracks.gain_lane.marquee.as_mut() else {
            return false;
        };
        m.marquee.update(pos);
        if !m.inline || (!m.marquee.crossed_threshold() && !m.explicit) {
            return false;
        }
        let Some(state) = self.state.as_ref() else {
            return false;
        };
        let grid = self.timeline_nav.snap_grid.with_platform_modifier(free);
        let beat = |x: f32| {
            pointer_beat(
                &state.project,
                grid,
                m.viewport,
                m.rect,
                x.clamp(m.rect[0], m.rect[0] + m.rect[2]),
            )
        };
        let origin = m.marquee.origin();
        let Some((a, b)) = beat(origin[0]).zip(beat(pos[0])) else {
            return false;
        };
        let group = &mut self.tracks.automation_view.devices.group;
        let multi = group.select(
            crate::editor::device_automation::group::Lane::Volume(m.track),
            origin[1],
            pos[1],
            a,
            b,
        );
        let hits: Vec<_> = state
            .project
            .track(m.track)
            .into_iter()
            .flat_map(|t| t.gain_envelope())
            .filter(|p| p.beat >= a.min(b) && p.beat < a.max(b))
            .map(|p| p.beat)
            .collect();
        let selection = if multi {
            Vec::new()
        } else {
            m.mode.combine(&m.base_selection, &hits)
        };
        self.tracks.gain_lane.draft = None;
        self.tracks.gain_lane.set_selection(selection, None);
        true
    }

    pub(super) fn move_gain_pointer(&mut self, pos: [f32; 2], free: bool) -> bool {
        if pos.iter().any(|value| !value.is_finite()) {
            return false;
        }
        let Some(state) = self.state.as_ref().cloned() else {
            return false;
        };
        if self.move_volume_range(pos, free) {
            return true;
        }
        if let Some(marquee_draft) = self.tracks.gain_lane.marquee.as_mut() {
            marquee_draft.marquee.update(pos);
            if marquee_draft.explicit || marquee_draft.marquee.crossed_threshold() {
                // Dragging across blank space promotes from blank-click add to marquee selection.
                self.tracks.gain_lane.draft = None;
                let track_id = marquee_draft.track;
                let viewport = marquee_draft.viewport;
                let rect = marquee_draft.rect;
                let mode = marquee_draft.mode;
                let base_selection = marquee_draft.base_selection.clone();
                let marquee = marquee_draft.marquee;
                if let Some(track) = state.project.track(track_id) {
                    let hits = marquee.hits(track.gain_envelope().iter().filter_map(|point| {
                        let frame = state.project.tempo_map().beat_to_frame(point.beat).ok()?;
                        let x = rect[0] + viewport.fraction(frame)? * rect[2];
                        let y = rect[1] + rect[3] * (1.0 - gain_display_position(point.gain));
                        Some((point.beat, [x, y]))
                    }));
                    let combined = mode.combine(&base_selection, &hits);
                    self.tracks.gain_lane.set_selection(combined, None);
                    self.tracks.gain_lane.gain = None;
                    self.tracks.gain_lane.error = None;
                }
                return true;
            }
        }
        if let Some(group_draft) = self.tracks.gain_lane.group_draft.as_mut() {
            let origin = group_draft.origin;
            let viewport = group_draft.viewport;
            let rect = group_draft.rect;
            let grabbed = group_draft.grabbed;
            let (new_beat, new_display, exact_grabbed_gain) =
                if let Some(mut snap) = group_draft.snap {
                    snap.cursor = pos;
                    let hovered = find_gain_snap_target(
                        &state.project,
                        group_draft.rest.iter(),
                        viewport,
                        rect,
                        pos,
                    );
                    snap.target = hovered;
                    group_draft.snap = Some(snap);
                    let Some(hovered) = hovered else {
                        return true;
                    };
                    (
                        snap.locked_beat,
                        gain_display_position(hovered.gain),
                        Some(hovered.gain),
                    )
                } else {
                    if let Some(release_pos) = group_draft.snap_release_pos {
                        if (pos[0] - release_pos[0]).hypot(pos[1] - release_pos[1]) <= 2.0 {
                            return true;
                        }
                        group_draft.snap_release_pos = None;
                    }
                    let new_beat = if (pos[0] - origin[0]).abs() > 2.0 {
                        let Some(beat) = pointer_beat(
                            &state.project,
                            self.timeline_nav.snap_grid.with_platform_modifier(free),
                            viewport,
                            rect,
                            pos[0],
                        ) else {
                            return false;
                        };
                        beat
                    } else {
                        grabbed.beat
                    };
                    let new_display = if (pos[1] - origin[1]).abs() > 2.0 {
                        (1.0 - (pos[1] - rect[1]) / rect[3]).clamp(0.0, 1.0)
                    } else {
                        gain_display_position(grabbed.gain)
                    };
                    (new_beat, new_display, None)
                };
            let beat_delta = i128::from(new_beat.raw()) - i128::from(grabbed.beat.raw());
            let display_delta = new_display - gain_display_position(grabbed.gain);

            let mut moved_group = Vec::with_capacity(group_draft.group.len());
            let mut moved_beats = Vec::with_capacity(group_draft.group.len());
            for &original in &group_draft.group {
                let Some(raw) = i128::from(original.beat.raw())
                    .checked_add(beat_delta)
                    .and_then(|v| u64::try_from(v).ok())
                else {
                    self.tracks.gain_lane.error =
                        Some("group move refused · beat out of range".into());
                    return true;
                };
                let beat = BeatTime::from_raw(raw);
                let gain = if original.beat == grabbed.beat
                    && let Some(exact) = exact_grabbed_gain
                {
                    exact
                } else {
                    let display =
                        (gain_display_position(original.gain) + display_delta).clamp(0.0, 1.0);
                    gain_from_display_position(display)
                };
                moved_beats.push(beat);
                moved_group.push(GainPoint {
                    beat,
                    gain,
                    ..original
                });
            }
            let mut candidate = Vec::with_capacity(group_draft.rest.len() + moved_group.len());
            candidate.extend_from_slice(&group_draft.rest);
            candidate.extend(moved_group);
            candidate.sort_by_key(|pt| pt.beat);
            let has_duplicate_beat = candidate
                .windows(2)
                .any(|pair| pair[0].beat == pair[1].beat);
            if has_duplicate_beat {
                self.tracks.gain_lane.error = Some("group move refused · beat is occupied".into());
                return true;
            }
            if let Err(reason) = hex_project::validate_gain_envelope(&candidate) {
                self.tracks.gain_lane.error = Some(reason.0.into());
                return true;
            }
            group_draft.preview = candidate;
            group_draft.selected_after = moved_beats;
            group_draft.primary_after = new_beat;
            self.tracks.gain_lane.error = None;
            return true;
        }
        let Some(draft) = self.tracks.gain_lane.draft.as_mut() else {
            return false;
        };
        let Some((origin, viewport, rect)) = draft.pointer else {
            return false;
        };
        if let Some(mut snap) = draft.snap {
            snap.cursor = pos;
            let hovered = state.project.track(draft.track).and_then(|track| {
                find_gain_snap_target(
                    &state.project,
                    track
                        .gain_envelope()
                        .iter()
                        .filter(|p| draft.from != Some(p.beat)),
                    viewport,
                    rect,
                    pos,
                )
            });
            snap.target = hovered;
            draft.snap = Some(snap);
            if let Some(hovered) = hovered {
                draft.point.beat = snap.locked_beat;
                draft.point.gain = hovered.gain;
            }
        } else {
            if let Some(release_pos) = draft.snap_release_pos {
                if (pos[0] - release_pos[0]).hypot(pos[1] - release_pos[1]) <= 2.0 {
                    return true;
                }
                draft.snap_release_pos = None;
            }
            // A click preserves the exact authored BeatTime, even when several beats share a frame.
            if (pos[0] - origin[0]).abs() > 2.0 {
                let Some(beat) = pointer_beat(
                    &state.project,
                    self.timeline_nav.snap_grid.with_platform_modifier(free),
                    viewport,
                    rect,
                    pos[0],
                ) else {
                    return false;
                };
                draft.point.beat = beat;
            }
            if (pos[1] - origin[1]).abs() > 2.0 {
                draft.point.gain = pointer_gain(rect, pos[1]);
            }
        }
        self.tracks.gain_lane.error = state
            .project
            .track(draft.track)
            .and_then(|track| replacement(track.gain_envelope(), draft.from, draft.point).err())
            .map(str::to_owned);
        true
    }

    pub(super) fn finish_gain_pointer(&mut self, pos: [f32; 2], free: bool) -> bool {
        if self.move_volume_range(pos, free) {
            self.tracks.gain_lane.marquee = None;
            return true;
        }
        if let Some(marquee_draft) = self.tracks.gain_lane.marquee.take() {
            let mut marquee = marquee_draft.marquee;
            marquee.update(pos);
            if marquee_draft.explicit || marquee.crossed_threshold() {
                self.tracks.gain_lane.draft = None;
                if let Some(state) = self.state.as_ref()
                    && let Some(track) = state.project.track(marquee_draft.track)
                {
                    let hits = marquee.hits(track.gain_envelope().iter().filter_map(|point| {
                        let frame = state.project.tempo_map().beat_to_frame(point.beat).ok()?;
                        let x = marquee_draft.rect[0]
                            + marquee_draft.viewport.fraction(frame)? * marquee_draft.rect[2];
                        let y = marquee_draft.rect[1]
                            + marquee_draft.rect[3] * (1.0 - gain_display_position(point.gain));
                        Some((point.beat, [x, y]))
                    }));
                    let combined = marquee_draft
                        .mode
                        .combine(&marquee_draft.base_selection, &hits);
                    self.tracks.gain_lane.set_selection(combined, None);
                    self.tracks.gain_lane.gain = None;
                    self.tracks.gain_lane.error = None;
                }
                return true;
            }
            // Blank click below marquee threshold: fall through to commit the blank-click point draft.
        }
        if self.tracks.gain_lane.group_draft.is_some() {
            self.move_gain_pointer(pos, free);
            let Some(group_draft) = self.tracks.gain_lane.group_draft.take() else {
                return false;
            };
            let Some(state) = self.state.as_ref() else {
                return true;
            };
            if group_draft.generation != self.project_generation
                || group_draft.revision != state.revision
                || self.tracks.gain_lane.track != Some(group_draft.track)
            {
                self.tracks.gain_lane.error = Some("gain draft refused · project changed".into());
                return true;
            }
            let Some(track) = state.project.track(group_draft.track) else {
                return true;
            };
            if group_draft.preview == track.gain_envelope() {
                // Zero-motion click on a member of a multi-selection collapses to that point.
                self.tracks
                    .gain_lane
                    .set_single_selection(Some(group_draft.grabbed.beat));
                self.tracks.gain_lane.gain = None;
                self.tracks.gain_lane.error = None;
                return true;
            }
            self.tracks
                .gain_lane
                .set_selection(group_draft.selected_after, Some(group_draft.primary_after));
            self.submit_gain_group(group_draft.track, group_draft.revision, group_draft.preview);
            return true;
        }
        if self
            .tracks
            .gain_lane
            .draft
            .is_none_or(|d| d.pointer.is_none())
        {
            return false;
        }
        self.move_gain_pointer(pos, free);
        self.finish_gain_draft();
        true
    }
}
