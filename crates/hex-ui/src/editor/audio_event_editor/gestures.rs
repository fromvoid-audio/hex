//! Pointer drag updates, top-edge Option-drag axis disambiguation, gain drag,
//! modifier refresh, and release handling for the audio event editor.

use super::*;

const TOP_EDGE_OPTION_DRAG_THRESHOLD: f32 = 3.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TopEdgeOptionAxis {
    Pending,
    Gain,
    Move,
}

/// Disambiguates an Option-drag started on an audio event's top edge once
/// pointer travel reaches the drag threshold: horizontal motion promotes to an
/// event duplicate/move drag, while vertical motion commits to event gain.
fn resolve_top_edge_option_axis(dx: f32, dy: f32, can_move: bool) -> TopEdgeOptionAxis {
    if !dx.is_finite() || !dy.is_finite() {
        return TopEdgeOptionAxis::Pending;
    }
    let abs_x = dx.abs();
    let abs_y = dy.abs();
    if can_move && abs_x >= TOP_EDGE_OPTION_DRAG_THRESHOLD && abs_x > abs_y {
        TopEdgeOptionAxis::Move
    } else if abs_y >= TOP_EDGE_OPTION_DRAG_THRESHOLD && (!can_move || abs_y >= abs_x) {
        TopEdgeOptionAxis::Gain
    } else {
        TopEdgeOptionAxis::Pending
    }
}

impl EditorView {
    // Releasing outside the waveform ends the same edit as releasing
    // inside it. Only explicit cancellation discards held input.
    pub(super) fn event_release_pointer(&mut self, x: f32, modifiers: gpui::Modifiers) {
        self.event_update_pointer(x, modifiers);
        if let Some(gesture) = self.audio_detail.event.gesture.take() {
            if let Kind::PlayStart { position, .. } = gesture.kind {
                if position != gesture.anchor
                    && let Some((clip, _, _)) = self.event_context()
                {
                    self.finish_held_play_start_audition();
                    self.commit_audio_clip_loop(
                        clip,
                        hex_project::AudioViewResizeOperation::PlayStart { position },
                    );
                    self.settle_released_play_start_audition(clip);
                } else {
                    self.sync_held_play_start_audition();
                }
            } else if let Kind::ClipEnd { position } = gesture.kind {
                if position != gesture.anchor
                    && let Some((clip, _, _)) = self.event_context()
                {
                    self.commit_audio_clip_loop(
                        clip,
                        hex_project::AudioViewResizeOperation::ClipEnd { position },
                    );
                }
            } else if let Kind::WarpMarker {
                source_frame,
                beat,
                event,
            } = gesture.kind
            {
                if gesture.moved {
                    if let Some(event) = event {
                        self.commit_event_marker(event, source_frame, Some(beat));
                    } else {
                        self.finish_event_warp_drag(source_frame, beat);
                    }
                }
            } else if let Kind::Header {
                event, modifiers, ..
            } = gesture.kind
            {
                if let Some(clip) = self
                    .detail_clip_id()
                    .and_then(|id| self.state.as_ref()?.project.editable_audio_clip(id))
                    && let Ok(events) = clip.editable_audio_events_view()
                {
                    self.audio_detail
                        .event
                        .select_header(event.id, &events.events, modifiers);
                }
            } else if let Kind::Move { event, .. } | Kind::Slide(event) = gesture.kind
                && !gesture.moved
            {
                self.audio_detail.event.select_only(Some(event.id));
            } else if let Some(operation) = gesture.operation {
                self.event_commit(operation);
            }
        }
    }

    pub(super) fn maybe_promote_gain_to_move(
        &mut self,
        x: f32,
        y: f32,
        modifiers: gpui::Modifiers,
    ) -> bool {
        if !x.is_finite() || !y.is_finite() || !self.event_context_current() || self.edit_pending()
        {
            return false;
        }
        let Some(gesture) = self.audio_detail.event.gesture.as_mut() else {
            return false;
        };
        if gesture.moved {
            return false;
        }
        let Kind::Gain {
            move_event: Some(event),
            move_limits,
            origin_y,
            ..
        } = gesture.kind
        else {
            return false;
        };
        if resolve_top_edge_option_axis(x - gesture.origin_x, y - origin_y, true)
            != TopEdgeOptionAxis::Move
        {
            return false;
        }
        gesture.kind = Kind::Move {
            event,
            limits: move_limits,
            duplicate: modifiers.alt,
        };
        gesture.operation = None;
        gesture.placement = None;
        self.audio_detail.event.retained_selection = None;
        self.set_held_gain_audition(None);
        self.event_update_pointer(x, modifiers);
        true
    }

    fn selected_event_gains(&self) -> Option<Vec<(u64, hex_project::ClipGain)>> {
        let selection = &self.audio_detail.event;
        let clip = self
            .state
            .as_ref()?
            .project
            .editable_audio_clip(selection.owner?.0)?;
        let events = clip.editable_audio_events_view().ok()?;
        let gains: Vec<_> = events
            .events
            .iter()
            .filter(|e| selection.contains_event(e.id))
            .map(|e| (e.id, e.gain))
            .collect();
        (gains.len() == selection.selected_ids().count()).then_some(gains)
    }

    pub(super) fn event_update_gain(&mut self, x: f32, y: f32, fine: bool) {
        if !x.is_finite() || !y.is_finite() || !self.event_context_current() || self.edit_pending()
        {
            self.audio_detail.event.gesture = None;
            self.set_held_gain_audition(None);
            return;
        }
        use hex_project::ClipGain;
        let group = if self.audio_detail.event.multiple() {
            let Some(gains) = self.selected_event_gains() else {
                self.audio_detail.event.gesture = None;
                self.set_held_gain_audition(None);
                return;
            };
            Some(gains)
        } else {
            None
        };
        let Some(gesture) = self.audio_detail.event.gesture.as_mut() else {
            return;
        };
        let Kind::Gain {
            event,
            move_event,
            origin_y,
            last_y,
            value,
            ..
        } = &mut gesture.kind
        else {
            return;
        };
        // Stop the whole selection at the first limit to preserve relative levels.
        let mut low = ClipGain::MIN_MILLIDB;
        let mut high = ClipGain::MAX_MILLIDB;
        if let Some(gains) = &group {
            for (_, gain) in gains {
                let offset = gain.millidb() - event.gain.millidb();
                low = low.max(ClipGain::MIN_MILLIDB - offset);
                high = high.min(ClipGain::MAX_MILLIDB - offset);
            }
        }
        *value = (*value + (f64::from(*last_y) - f64::from(y)) * if fine { 10.0 } else { 100.0 })
            .clamp(f64::from(low), f64::from(high));
        *last_y = y;
        if !gesture.moved
            && resolve_top_edge_option_axis(
                x - gesture.origin_x,
                y - *origin_y,
                move_event.is_some(),
            ) == TopEdgeOptionAxis::Gain
        {
            gesture.moved = true;
        }
        let millidb = if gesture.moved {
            value.round() as i32
        } else {
            event.gain.millidb()
        };
        let operation = if let Some(mut gains) = group {
            let delta = millidb - event.gain.millidb();
            if delta == 0 {
                None
            } else {
                for (_, gain) in &mut gains {
                    let Ok(next) = ClipGain::new(gain.millidb() + delta) else {
                        return;
                    };
                    *gain = next;
                }
                Some(AudioEventEdit::SetGains { gains })
            }
        } else {
            ClipGain::new(millidb)
                .ok()
                .filter(|gain| *gain != event.gain)
                .map(|gain| match &self.audio_detail.event.retained_selection {
                    Some((sources, id)) if *id == event.id => AudioEventEdit::SetRetainedGain {
                        sources: sources.clone(),
                        event: event.id,
                        gain,
                    },
                    _ => AudioEventEdit::SetGain {
                        event: event.id,
                        gain,
                    },
                })
        };
        if gesture.operation != operation {
            gesture.operation = operation;
            let edit = self.audio_detail.event.owner.and_then(|(clip, _)| {
                use hex_session::service::GainEdit;
                match self
                    .audio_detail
                    .event
                    .gesture
                    .as_ref()?
                    .operation
                    .as_ref()?
                {
                    AudioEventEdit::SetGains { gains } => Some(GainEdit::Events {
                        clip,
                        gains: gains.as_slice().into(),
                    }),
                    AudioEventEdit::SetGain { event, gain } => Some(GainEdit::Event {
                        clip,
                        sources: Default::default(),
                        event: *event,
                        gain: *gain,
                    }),
                    AudioEventEdit::SetRetainedGain {
                        sources,
                        event,
                        gain,
                    } => Some(GainEdit::Event {
                        clip,
                        sources: sources.as_slice().into(),
                        event: *event,
                        gain: *gain,
                    }),
                    _ => None,
                }
            });
            self.set_held_gain_audition(edit);
        }
    }

    pub(in crate::editor) fn event_gain_held(&self) -> bool {
        self.state
            .as_ref()
            .is_some_and(|state| state.revision == self.audio_detail.event.revision)
            && self.detail_clip_id().is_some_and(|clip| {
                self.audio_detail.event.owner == Some((clip, self.project_generation))
            })
            && self
                .audio_detail
                .event
                .gesture
                .as_ref()
                .is_some_and(|gesture| matches!(gesture.kind, Kind::Gain { .. } | Kind::Fade(_)))
    }

    pub(super) fn event_update_pointer(&mut self, x: f32, modifiers: gpui::Modifiers) {
        let platform = modifiers.secondary();
        if let Some(Kind::Fade(fade)) = self.audio_detail.event.gesture.as_ref().map(|g| g.kind) {
            self.event_update_fade_pointer(
                x,
                fade.last_y,
                platform,
                modifiers.shift,
                modifiers.alt,
            );
            return;
        }
        let recovering_play_start = self
            .audio_detail
            .event
            .gesture
            .as_ref()
            .is_some_and(|g| matches!(g.kind, Kind::PlayStart { .. }))
            && self
                .detail_clip_id()
                .is_some_and(|clip| self.recovering_clip_play_start(clip));
        if !self.event_context_current() || (self.edit_pending() && !recovering_play_start) {
            self.audio_detail.event.gesture = None;
            self.sync_held_play_start_audition();
            return;
        }
        let Some(held) = self.audio_detail.event.gesture.as_mut() else {
            return;
        };
        if let Kind::Move { duplicate, .. } = &mut held.kind
            && *duplicate != modifiers.alt
        {
            *duplicate = modifiers.alt;
            // A refused destination must never commit a preview from the previous mode.
            held.operation = None;
            held.placement = None;
        }
        let mut gesture = held.clone();
        gesture.pointer_x = x;
        if !matches!(gesture.kind, Kind::Select) && !gesture.moved {
            if (x - gesture.origin_x).abs() < 3.0 {
                self.audio_detail.event.gesture = Some(gesture);
                return;
            }
            gesture.moved = true;
            if let Kind::Header {
                event,
                modifiers,
                limits,
            } = gesture.kind
            {
                if modifiers.shift {
                    self.audio_detail.event.select_only(None);
                    gesture.kind = Kind::Select;
                } else {
                    self.audio_detail.event.focus_event(event.id);
                    gesture.kind = Kind::Move {
                        event,
                        limits,
                        duplicate: false,
                    };
                }
            }
        }

        let Some((_, root, _)) = self.event_context() else {
            return;
        };
        let grid = if self.audio_detail.event.inline_drag().is_some() {
            self.timeline_nav.snap_grid
        } else {
            self.audio_detail.event.grid
        };
        let Some(raw) = self.event_pointer_position(x, grid != SnapGrid::Off) else {
            return;
        };
        let position = self.event_pointer_position(x, platform).unwrap_or(raw);
        // A header drag can temporarily slip the source. A slip begun on
        // the waveform stays a slip even if the keys rise before mouse-up.
        let action = match gesture.kind {
            Kind::Move { event, .. } if platform && modifiers.alt => Kind::Slide(event),
            kind => kind,
        };
        match action {
            Kind::PlayStart {
                recovery_attempted, ..
            } => {
                let Some(position) = self.audio_play_start_at_pointer(&root, &gesture, x, platform)
                else {
                    return;
                };
                gesture.kind = Kind::PlayStart {
                    position,
                    recovery_attempted,
                };
            }
            Kind::ClipEnd { .. } => {
                let Some(position) = self.audio_clip_end_at_pointer(&root, &gesture, x, platform)
                else {
                    return;
                };
                gesture.kind = Kind::ClipEnd { position };
            }
            Kind::WarpMarker {
                source_frame,
                event,
                ..
            } => {
                let beat = if let Some(event) = event {
                    self.drag_scoped_marker(event, source_frame, gesture.anchor, position)
                } else {
                    markers::drag_beat(&root, source_frame, gesture.anchor, position)
                };
                let Some(beat) = beat else {
                    return;
                };
                gesture.kind = Kind::WarpMarker {
                    source_frame,
                    beat,
                    event,
                };
            }
            Kind::Select => {
                self.audio_detail.event.range =
                    Some((gesture.anchor.min(position), gesture.anchor.max(position)));
                self.audio_detail.event.cursor = position;
            }
            Kind::RangeMove { start, end } => {
                let candidate = (i128::from(start) + i128::from(raw) - i128::from(gesture.anchor))
                    .clamp(
                        i128::from(content_bounds(&root).0),
                        i128::from(
                            content_bounds(&root)
                                .1
                                .saturating_sub(end - start)
                                .max(content_bounds(&root).0),
                        ),
                    ) as u64;
                let destination = self
                    .event_snap_position(candidate, platform)
                    .unwrap_or(candidate)
                    .clamp(
                        content_bounds(&root).0,
                        content_bounds(&root)
                            .1
                            .saturating_sub(end - start)
                            .max(content_bounds(&root).0),
                    );
                gesture.operation = Some(AudioEventEdit::MoveRange {
                    start,
                    end,
                    destination,
                    fade_ms: self.settings.track_defaults.auto_split_fade_ms(),
                });
            }
            Kind::Slide(_) => {
                let ticks = self.state.as_ref().and_then(|state| {
                    let tempo = state.project.tempo_map();
                    let from = root.root_frame_at(gesture.anchor, tempo).ok()?;
                    let to = root.root_frame_at(raw, tempo).ok()?;
                    i64::try_from(i128::from(from) - i128::from(to)).ok()
                });
                gesture.operation = ticks.filter(|&ticks| ticks != 0).map(|ticks| {
                    AudioEventEdit::Transform(AudioEventTransform::Slide {
                        events: self.audio_detail.event.selected_ids().collect(),
                        ticks,
                    })
                });
                gesture.placement = None;
            }
            Kind::FreeRangeMove { .. }
            | Kind::Move {
                limits: Some(_), ..
            } => self.update_free_event_placement(&mut gesture, x, platform),
            Kind::Move {
                event,
                limits: None,
                duplicate,
            } => {
                gesture.placement = None;
                let candidate =
                    (i128::from(event.start) + i128::from(raw) - i128::from(gesture.anchor)).clamp(
                        i128::from(content_bounds(&root).0),
                        i128::from(
                            content_bounds(&root)
                                .1
                                .saturating_sub(event.length())
                                .max(content_bounds(&root).0),
                        ),
                    ) as u64;
                let start = self
                    .event_snap_position(candidate, platform)
                    .unwrap_or(candidate)
                    .clamp(
                        content_bounds(&root).0,
                        content_bounds(&root)
                            .1
                            .saturating_sub(event.length())
                            .max(content_bounds(&root).0),
                    );
                gesture.operation = if self.audio_detail.event.multiple() {
                    self.audio_detail
                        .event
                        .group_placement(event, i128::from(start), duplicate)
                } else if duplicate {
                    i64::try_from(start)
                        .ok()
                        .map(|start| AudioEventEdit::Duplicate {
                            event: event.id,
                            start,
                        })
                } else {
                    Some(AudioEventEdit::Move {
                        event: event.id,
                        start,
                    })
                };
            }
            Kind::Leading(event) | Kind::Trailing(event) => {
                let (lo, hi) = content_bounds(&root);
                let (start, end) = if matches!(gesture.kind, Kind::Leading(_)) {
                    (
                        position.clamp(lo.min(event.end - 1), event.end - 1),
                        event.end,
                    )
                } else {
                    (
                        event.start,
                        position.clamp(event.start + 1, hi.max(event.start + 1)),
                    )
                };
                let id = event.id;
                gesture.placement = None;
                gesture.operation =
                    ((start, end) != (event.start, event.end)).then_some(if modifiers.alt {
                        AudioEventEdit::Transform(AudioEventTransform::Loop {
                            event: id,
                            start,
                            end,
                        })
                    } else if modifiers.shift {
                        AudioEventEdit::Transform(AudioEventTransform::Stretch {
                            event: id,
                            start,
                            end,
                        })
                    } else {
                        AudioEventEdit::Trim {
                            event: id,
                            start,
                            end,
                        }
                    });
            }
            Kind::Header { .. } | Kind::Fade(_) | Kind::Gain { .. } => return,
        }
        if let Some(operation @ AudioEventEdit::Transform(_)) = &gesture.operation {
            match self.placement_preview_result(operation) {
                Ok(placement) => gesture.placement = placement,
                Err(error) => {
                    gesture.operation = None;
                    self.error = Some(error.0.into());
                }
            }
        }
        if gesture.placement.is_some() && self.audio_detail.event.viewport.is_none() {
            self.store_event_camera(self.event_frame_window(&root));
        }
        let play_start = matches!(gesture.kind, Kind::PlayStart { .. });
        self.audio_detail.event.gesture = Some(gesture);
        if play_start {
            self.sync_held_play_start_audition();
        }
    }

    pub(in crate::editor) fn refresh_audio_event_modifiers(
        &mut self,
        modifiers: gpui::Modifiers,
    ) -> bool {
        let Some((pointer, kind)) = self
            .audio_detail
            .event
            .gesture
            .as_ref()
            .map(|g| (g.pointer_x, g.kind))
        else {
            return false;
        };
        if matches!(kind, Kind::Gain { .. }) {
            return false;
        }
        if let Kind::Fade(fade) = kind {
            return self.event_update_fade_pointer(
                pointer,
                fade.last_y,
                modifiers.secondary(),
                modifiers.shift,
                modifiers.alt,
            );
        }
        self.event_update_pointer(pointer, modifiers);
        true
    }
}

#[cfg(test)]
mod top_edge_option_unit_tests {
    use super::super::view;
    use super::*;

    #[test]
    fn gain_strip_geometry_matches_visual_strip_and_excludes_margins() {
        // Event sits at EVENT_TOP (25.0) with a 1 px border and 4 px inner gain
        // strip (26.0..30.0), inset 10 px from each outer edge, min width 28 px.
        assert!(view::gain_strip_contains(25.0, 50.0, 0.0, 100.0));
        assert!(view::gain_strip_contains(26.0, 50.0, 0.0, 100.0));
        assert!(view::gain_strip_contains(29.5, 50.0, 0.0, 100.0));
        assert!(!view::gain_strip_contains(24.5, 50.0, 0.0, 100.0));
        assert!(!view::gain_strip_contains(30.0, 50.0, 0.0, 100.0));
        // Horizontal insets match the rendered left/right 9 px inside the 1 px border.
        assert!(!view::gain_strip_contains(28.0, 9.5, 0.0, 100.0));
        assert!(view::gain_strip_contains(28.0, 10.0, 0.0, 100.0));
        assert!(view::gain_strip_contains(28.0, 90.0, 0.0, 100.0));
        assert!(!view::gain_strip_contains(28.0, 90.5, 0.0, 100.0));
        // Narrow events omit the gain strip so Option-drag duplicates cleanly.
        assert!(!view::gain_strip_contains(28.0, 14.0, 0.0, 27.0));
        assert!(view::gain_strip_contains(28.0, 14.0, 0.0, 28.0));
        // Non-finite coordinates are rejected.
        assert!(!view::gain_strip_contains(f32::NAN, 50.0, 0.0, 100.0));
        assert!(!view::gain_strip_contains(28.0, f32::INFINITY, 0.0, 100.0));
    }

    #[test]
    fn top_edge_option_axis_disambiguates_horizontal_duplicate_from_vertical_gain() {
        // Sub-threshold jitter stays pending so neither gesture locks prematurely.
        assert_eq!(
            resolve_top_edge_option_axis(2.0, 1.0, true),
            TopEdgeOptionAxis::Pending
        );
        assert_eq!(
            resolve_top_edge_option_axis(1.0, 2.0, true),
            TopEdgeOptionAxis::Pending
        );
        // Dominant horizontal travel promotes to duplicate/move even with small vertical wobble.
        assert_eq!(
            resolve_top_edge_option_axis(3.0, 0.0, true),
            TopEdgeOptionAxis::Move
        );
        assert_eq!(
            resolve_top_edge_option_axis(-5.0, 1.5, true),
            TopEdgeOptionAxis::Move
        );
        // Dominant vertical (or 45-degree diagonal) travel locks into gain.
        assert_eq!(
            resolve_top_edge_option_axis(0.0, 3.0, true),
            TopEdgeOptionAxis::Gain
        );
        assert_eq!(
            resolve_top_edge_option_axis(1.5, -4.0, true),
            TopEdgeOptionAxis::Gain
        );
        assert_eq!(
            resolve_top_edge_option_axis(3.0, 3.0, true),
            TopEdgeOptionAxis::Gain
        );
        // When move is unavailable, horizontal travel never promotes to move.
        assert_eq!(
            resolve_top_edge_option_axis(10.0, 0.0, false),
            TopEdgeOptionAxis::Pending
        );
        assert_eq!(
            resolve_top_edge_option_axis(10.0, 4.0, false),
            TopEdgeOptionAxis::Gain
        );
        // Non-finite deltas stay pending.
        assert_eq!(
            resolve_top_edge_option_axis(f32::NAN, 10.0, true),
            TopEdgeOptionAxis::Pending
        );
        assert_eq!(
            resolve_top_edge_option_axis(10.0, f32::NEG_INFINITY, true),
            TopEdgeOptionAxis::Pending
        );
    }
}
