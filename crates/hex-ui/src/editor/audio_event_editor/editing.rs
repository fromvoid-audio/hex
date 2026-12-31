//! Discrete audio-event edits: activation, retained selection traversal,
//! grouping, deletion, splitting, nudging, and select-all.

use super::*;

impl EditorView {
    pub(super) fn loop_selected_events(&mut self) {
        let detail = &self.audio_detail.event;
        if self.recording.computer_keyboard.enabled
            || detail.source_view
            || detail.pending.is_some()
            || detail.gesture.is_some()
            || detail.retained_selection.is_some()
            || !detail.retained_ancestors.is_empty()
            || !self.event_context_current()
        {
            return;
        }
        let transform = if let Some((start, end)) = detail.range.filter(|(a, b)| a < b) {
            AudioEventTransform::LoopRange { start, end }
        } else if detail.selected.is_some() {
            AudioEventTransform::LoopSelection {
                events: detail.selected_ids().collect(),
            }
        } else {
            return;
        };
        self.event_commit(AudioEventEdit::Transform(transform));
    }

    pub(in crate::editor) fn reverse_selected_events(&mut self) -> bool {
        let detail = &self.audio_detail.event;
        if !self.audio_detail.clip_view_open
            || self.device_panel.active
            || detail.source_view
            || !self.event_context_current()
        {
            return false;
        }
        let operation = if let Some((start, end)) = detail.range.filter(|(a, b)| a < b) {
            AudioEventEdit::ReverseRange { start, end }
        } else if detail.selected.is_some() {
            AudioEventEdit::Reverse {
                events: detail.selected_ids().collect(),
            }
        } else {
            return false;
        };
        if self.activation_gesture_blocked() || detail.pending.is_some() || detail.gesture.is_some()
        {
            self.error = Some("finish the current edit before reversing events".into());
        } else if detail.retained_selection.is_some() || !detail.retained_ancestors.is_empty() {
            self.error = Some("select the event header to reverse its complete source".into());
        } else {
            self.event_commit(operation);
        }
        true
    }

    /// Toggle the active time selection or explicitly selected event; retained
    /// geometry and source stay intact.
    pub(in crate::editor) fn event_toggle_active(&mut self) -> bool {
        if self.audio_detail.event.source_view || !self.event_context_current() {
            return false;
        }
        let range = self.audio_detail.event.range.filter(|(a, b)| a < b);
        let selected = self.audio_detail.event.selected;
        if range.is_none() && selected.is_none() {
            return false;
        }
        if self.activation_gesture_blocked()
            || self.audio_detail.event.pending.is_some()
            || self.audio_detail.event.gesture.is_some()
        {
            self.error = Some("finish the current edit before changing activation".into());
            return true;
        }
        let Some(state) = self.state.as_ref() else {
            return false;
        };
        let Some(clip) = self
            .detail_clip_id()
            .and_then(|id| state.project.editable_audio_clip(id))
        else {
            return false;
        };
        let Ok(events) = clip.editable_audio_events_view() else {
            return false;
        };
        if let Some((start, end)) = range {
            let Some(any_active) = events.range_has_active_events(start, end) else {
                return false;
            };
            self.event_commit(AudioEventEdit::SetRangeActive {
                start,
                end,
                active: !any_active,
            });
            return true;
        }
        let Some(selected) = selected else {
            return false;
        };
        let Some(event) = events.events.iter().find(|event| event.id == selected) else {
            return false;
        };
        if let Some((path, event_id)) = self.audio_detail.event.retained_selection.clone() {
            if path.first() != Some(&event.source) {
                self.error = Some("retained audio selection changed".into());
                return true;
            }
            let Some(inner) = retained_events(clip, &path) else {
                return false;
            };
            let Some(event) = inner.events.iter().find(|event| event.id == event_id) else {
                self.error = Some("retained audio selection changed".into());
                return true;
            };
            let active = !event.active;
            self.event_commit(AudioEventEdit::SetRetainedPathActive {
                sources: path,
                events: vec![event_id],
                active,
            });
            return true;
        }
        let selected = &self.audio_detail.event;
        let active = !events
            .events
            .iter()
            .any(|e| selected.contains_event(e.id) && e.active);
        self.event_commit(AudioEventEdit::SetActive {
            events: selected.selected_ids().collect(),
            active,
        });
        true
    }

    pub(super) fn event_retained_step(&mut self, forward: bool) {
        if self.activation_gesture_blocked()
            || self.audio_detail.event.pending.is_some()
            || self.audio_detail.event.gesture.is_some()
        {
            return;
        }
        let Some(state) = self.state.as_ref() else {
            return;
        };
        let Some(clip) = self
            .detail_clip_id()
            .and_then(|id| state.project.editable_audio_clip(id))
        else {
            return;
        };
        let Ok(events) = clip.editable_audio_events_view() else {
            return;
        };
        let Some(outer) = events
            .events
            .iter()
            .find(|event| Some(event.id) == self.audio_detail.event.selected)
        else {
            return;
        };
        let continuing = self
            .audio_detail
            .event
            .retained_selection
            .as_ref()
            .is_some_and(|(path, _)| path.first() == Some(&outer.source));
        if !continuing {
            self.audio_detail.event.retained_ancestors.clear();
        }
        let path = self
            .audio_detail
            .event
            .retained_selection
            .as_ref()
            .filter(|(path, _)| path.first() == Some(&outer.source))
            .map_or_else(|| vec![outer.source], |(path, _)| path.clone());
        let Some(inner) = retained_events(clip, &path) else {
            return;
        };
        if inner.events.is_empty() {
            return;
        }
        let current = self
            .audio_detail
            .event
            .retained_selection
            .as_ref()
            .filter(|(selected_path, _)| *selected_path == path)
            .and_then(|(_, id)| inner.events.iter().position(|event| event.id == *id));
        let index = match current {
            Some(index) if forward => (index + 1) % inner.events.len(),
            Some(index) => (index + inner.events.len() - 1) % inner.events.len(),
            None => 0,
        };
        self.audio_detail.event.retained_selection = Some((path, inner.events[index].id));
    }

    pub(super) fn event_retained_depth(&mut self, deeper: bool) {
        if self.activation_gesture_blocked()
            || self.audio_detail.event.pending.is_some()
            || self.audio_detail.event.gesture.is_some()
            || !self.event_context_current()
        {
            return;
        }
        let Some((mut path, selected)) = self.audio_detail.event.retained_selection.clone() else {
            return;
        };
        let Some(clip) = self.state.as_ref().and_then(|state| {
            self.detail_clip_id()
                .and_then(|id| state.project.editable_audio_clip(id))
        }) else {
            return;
        };
        let Some(current) = retained_events(clip, &path) else {
            return;
        };
        if deeper {
            let Some(event) = current.events.iter().find(|event| event.id == selected) else {
                return;
            };
            if event.source == 0 || path.len() >= hex_project::MAX_RETAINED_AUDIO_DEPTH {
                return;
            }
            path.push(event.source);
            let Some(next) = retained_events(clip, &path) else {
                return;
            };
            let Some(event) = next.events.first() else {
                return;
            };
            self.audio_detail.event.retained_ancestors.push(selected);
            self.audio_detail.event.retained_selection = Some((path, event.id));
        } else if path.len() > 1 {
            let Some(source) = path.pop() else {
                return;
            };
            let Some(parent) = retained_events(clip, &path) else {
                return;
            };
            let Some(parent_id) = self.audio_detail.event.retained_ancestors.last().copied() else {
                return;
            };
            let Some(event) = parent
                .events
                .iter()
                .find(|event| event.id == parent_id && event.source == source)
            else {
                return;
            };
            self.audio_detail.event.retained_ancestors.pop();
            self.audio_detail.event.retained_selection = Some((path, event.id));
        }
    }

    pub(in crate::editor) fn event_group_selected(&mut self) {
        if self.audio_detail.event.source_view
            || !self.event_context_current()
            || self.edit_pending()
            || self.audio_detail.event.pending.is_some()
        {
            return;
        }
        let Some(windows) = self.event_windows() else {
            return;
        };
        let (Some(&(start, _)), Some(&(_, end))) = (windows.first(), windows.last()) else {
            return;
        };
        if windows.len() > 1 {
            let Some(clip) = self
                .state
                .as_ref()
                .and_then(|state| state.project.editable_audio_clip(self.detail_clip_id()?))
            else {
                return;
            };
            let Ok(source) = clip.editable_audio_events_view() else {
                return;
            };
            if source.events.iter().any(|e| {
                e.start < end && e.end > start && !self.audio_detail.event.contains_event(e.id)
            }) {
                self.error = Some(
                    "the group would cover unselected audio · select the full range to include it"
                        .into(),
                );
                return;
            }
        }
        if start < end {
            self.event_commit(AudioEventEdit::GroupRange { start, end });
        }
    }

    pub(super) fn event_delete(&mut self) {
        let Some(windows) = self.event_windows() else {
            return;
        };
        if let &[(start, end)] = windows.as_slice() {
            self.event_commit(AudioEventEdit::Delete { start, end });
        } else {
            self.event_commit(AudioEventEdit::ReplaceWindows {
                windows,
                events: Vec::new(),
            });
        }
    }

    pub(in crate::editor) fn fade_selected_event(&mut self) {
        let selection = &self.audio_detail.event;
        if selection.source_view
            || selection.retained_selection.is_some()
            || selection.gesture.is_some()
            || !self.event_context_current()
        {
            return;
        }
        let Some(event) = selection.selected else {
            return;
        };
        let Some(state) = self.state.as_ref() else {
            return;
        };
        let Some(clip) = self
            .detail_clip_id()
            .and_then(|id| state.project.editable_audio_clip(id))
        else {
            return;
        };
        if selection.multiple() {
            let needs_fades = match clip.editable_audio_events_view() {
                Ok(source) => source
                    .events
                    .iter()
                    .any(|e| selection.contains_event(e.id) && e.fade.is_none()),
                Err(error) => {
                    self.error = Some(error.0.into());
                    return;
                }
            };
            if needs_fades {
                self.event_commit(AudioEventEdit::DefaultFades {
                    events: selection.selected_ids().collect(),
                    milliseconds: self.settings.track_defaults.split_fade_ms(),
                });
            }
            return;
        }
        match clip.default_event_fade(
            event,
            self.settings.track_defaults.split_fade_ms(),
            state.project.tempo_map(),
        ) {
            Ok(Some(fade)) => self.event_commit(AudioEventEdit::SetFade {
                event,
                fade: Some(fade),
            }),
            Ok(None) => {}
            Err(error) => self.error = Some(error.0.into()),
        }
    }

    pub(super) fn event_split(&mut self) {
        let Some((_, root, _)) = self.event_context() else {
            return;
        };
        let (start, end) =
            if let Some((start, end)) = self.audio_detail.event.range.filter(|(a, b)| a < b) {
                (start, Some(end))
            } else {
                let at = self.audio_detail.event.cursor;
                let (first, last) = editor_bounds(&root);
                if at <= first || at >= last {
                    return;
                }
                (at, None)
            };
        let operation = match (self.settings.track_defaults.auto_split_fade_ms(), end) {
            (Some(milliseconds), _) => AudioEventEdit::SplitWithAutoFade {
                start,
                end,
                milliseconds,
            },
            (None, Some(end)) => AudioEventEdit::SplitRange { start, end },
            (None, None) => AudioEventEdit::Split { at: start },
        };
        self.event_commit(operation);
    }

    pub(super) fn event_nudge(&mut self, right: bool, trim: bool, platform: bool) {
        let Some((clip_id, root, _)) = self.event_context() else {
            return;
        };
        let Some(state) = self.state.as_ref() else {
            return;
        };
        let Some(clip) = state.project.editable_audio_clip(clip_id) else {
            return;
        };
        let Ok(events) = clip.editable_audio_events_view() else {
            return;
        };
        let Some(event) = events
            .events
            .iter()
            .find(|e| Some(e.id) == self.audio_detail.event.selected)
            .copied()
        else {
            return;
        };
        let position = if trim { event.end } else { event.start };
        let tempo = state.project.tempo_map();
        let Ok(frame) = root.root_frame_at(position, tempo) else {
            return;
        };
        let frame = i128::from(clip.start()) + i128::from(frame);
        let Some(window) = self.event_project_window(&root) else {
            return;
        };
        let width = self
            .audio_detail
            .event
            .bounds
            .map_or(640.0, |b| f32::from(b.size.width));
        let Some(next) = self
            .audio_detail
            .event
            .grid
            .with_platform_modifier(platform)
            .adjacent_signed_frame(&state.project, frame, window, width, right)
        else {
            return;
        };
        if !trim
            && let Ok((first, last)) =
                state
                    .project
                    .audio_event_drag_bounds(clip_id, event.start, event.end)
        {
            let frame = next - i128::from(clip.start());
            let Ok(raw) = root.signed_root_position_at(frame, state.project.tempo_map()) else {
                return;
            };
            let start = raw.clamp(i128::from(first), i128::from(last)) as i64;
            let state = &self.audio_detail.event;
            if state.multiple() {
                if let Some(op) = state.group_placement(event, i128::from(start), false) {
                    self.event_commit(op);
                }
            } else {
                self.event_commit(AudioEventEdit::Place {
                    event: event.id,
                    start,
                });
            }
            return;
        }
        let Some(next) = self.event_position_from_signed_project_frame(&root, next) else {
            return;
        };
        if trim {
            if next > event.start {
                self.event_commit(AudioEventEdit::Trim {
                    event: event.id,
                    start: event.start,
                    end: next,
                });
            }
        } else {
            let bounds = content_bounds(&root);
            let start = next.clamp(
                bounds.0,
                bounds.1.saturating_sub(event.length()).max(bounds.0),
            );
            let state = &self.audio_detail.event;
            if state.multiple() {
                if let Some(op) = state.group_placement(event, i128::from(start), false) {
                    self.event_commit(op);
                }
            } else {
                self.event_commit(AudioEventEdit::Move {
                    event: event.id,
                    start,
                });
            }
        }
    }

    pub(super) fn event_select_all(&mut self) {
        if let Some((_, root, _)) = self.event_context() {
            self.advance_audio_event_selection_intent();
            self.audio_detail.event.select_only(None);
            self.audio_detail.event.range = Some(editor_bounds(&root));
            self.audio_detail.event.cursor = editor_bounds(&root).0;
        }
    }
}
