//! Time-span or whole-clip Arrangement grouping from the focused editor shortcut.
use super::{EditorMode, EditorView};
use gpui::Window;
use hex_session::service::Request;

impl EditorView {
    pub(super) fn duplicate_as_loop(&mut self, window: &Window) -> bool {
        if self.mode != EditorMode::Arrangement || !self.focus.is_focused(window) {
            return false;
        }
        if self.edit_pending() || self.persistence.close_prompt_open {
            self.error = Some("finish the current edit before extending a loop".into());
            return true;
        }
        let Some(state) = &self.state else {
            return false;
        };
        if self
            .interaction
            .time_selection
            .is_some_and(|s| s.anchor_frame != s.end_frame)
        {
            let Some(range) = self.content_time_selection() else {
                self.error = Some("time selection no longer belongs to current tracks".into());
                return true;
            };
            let request = Request::GroupTimeRange {
                project_generation: self.project_generation,
                revision: state.revision,
                range,
                mode: hex_project::TimeRangeGrouping::LoopDuplicate,
            };
            self.prepare_group_selection(true, None);
            if !self.enqueue(request) {
                self.retire_group_selection();
            }
            return true;
        }
        let ids = self.selected_clip_ids();
        let [clip] = ids.as_slice() else {
            if !ids.is_empty() {
                self.error = Some("select one clip or a time range to loop".into());
            }
            return !ids.is_empty();
        };
        match state.project.duplicate_as_loop(*clip) {
            Ok(command) => {
                self.enqueue(Request::Edit(command));
            }
            Err(error) => self.error = Some(error.to_string().into()),
        }
        true
    }

    pub(super) fn group_selected_clips(&mut self, window: &Window, repeat: bool) {
        if self.mode != EditorMode::Arrangement
            || !self.focus.is_focused(window)
            || self.midi_editor.focus.is_focused(window)
            || self.audio_detail.focus.is_focused(window)
            || self.recording.computer_keyboard.accepts_key("g")
        {
            return;
        }
        if self.persistence.close_prompt_open {
            self.error = Some("finish the close action before editing".into());
            return;
        }
        if self.edit_pending() {
            self.error = Some("applying edit · wait before grouping clips".into());
            return;
        }
        let has_range = self
            .interaction
            .time_selection
            .is_some_and(|range| range.anchor_frame != range.end_frame);
        if repeat && (!has_range || self.interaction.time_selection_project_scope) {
            self.error = Some("select one cycle on an audio lane to regroup a loop".into());
            return;
        }
        if has_range {
            if self.interaction.time_selection_project_scope
                && self.create_section_in_selected_gap()
            {
                return;
            }
            let Some(range) = self.normalized_time_selection() else {
                self.error = Some("time selection no longer belongs to current tracks".into());
                return;
            };
            let Some(revision) = self.state.as_ref().map(|state| state.revision) else {
                return;
            };
            self.prepare_group_selection(true, (!repeat).then_some(revision));
            if !self.enqueue(Request::GroupTimeRange {
                project_generation: self.project_generation,
                revision,
                range,
                mode: if repeat {
                    hex_project::TimeRangeGrouping::Repeat
                } else if self.interaction.time_selection_project_scope {
                    hex_project::TimeRangeGrouping::Existing
                } else {
                    hex_project::TimeRangeGrouping::CreateIfEmpty
                },
            }) {
                self.retire_group_selection();
            }
            return;
        }
        let clips = self.selected_clip_ids();
        if clips.is_empty() {
            // A section span is the only grouping selection: merge it rather
            // than dropping `g` when the stricter section-focus test fails.
            if !self.merge_section_span_selection() {
                self.error = Some("select a clip, a time range or two scenes to group".into());
            }
            return;
        }
        let Some(revision) = self.state.as_ref().map(|state| state.revision) else {
            return;
        };
        self.prepare_group_selection(false, Some(revision));
        if !self.enqueue(Request::GroupClips {
            project_generation: self.project_generation,
            revision,
            clips,
        }) {
            self.retire_group_selection();
        }
    }

    pub(super) fn consolidate_selected_clips(&mut self, window: &Window) {
        if self.mode != EditorMode::Arrangement
            || !self.focus.is_focused(window)
            || self.midi_editor.focus.is_focused(window)
            || self.audio_detail.focus.is_focused(window)
            || self.timeline_nav.sections.naming()
            || self.tracks.name.is_editing()
            || self.interaction.clip_name_edit.is_some()
            || self.has_blocking_overlay()
            || self.persistence.save_dialog_open
            || self.persistence.export_dialog_open
        {
            return;
        }
        if self.persistence.close_prompt_open {
            self.error = Some("finish the close action before editing".into());
            return;
        }
        self.consolidate_selection();
    }

    pub(super) fn retry_group_as_consolidation(&mut self, before: Selection) {
        if self.mode == EditorMode::Arrangement
            && !self.edit_pending()
            && !self.persistence.close_prompt_open
            && !self.has_blocking_overlay()
            && before.matches(self)
        {
            self.consolidate_selection();
        }
    }

    fn consolidate_selection(&mut self) {
        if self
            .interaction
            .time_selection
            .is_some_and(|range| range.anchor_frame != range.end_frame)
        {
            self.consolidate_time_selection();
            return;
        }
        let clips = self.selected_clip_ids();
        if clips.is_empty() {
            self.error = Some("select clips or a time range to consolidate".into());
            return;
        }
        let Some(state) = self.state.as_ref() else {
            return;
        };
        let revision = state.revision;
        let has_audio = clips.iter().any(|id| state.project.clip(*id).is_some());
        let has_midi = clips
            .iter()
            .any(|id| state.project.midi_clip(*id).is_some());
        if has_audio && has_midi {
            self.error = Some("audio and midi cannot share one clip; select one kind".into());
            return;
        }
        if has_audio {
            self.consolidate_audio(clips, None);
            return;
        }
        if self.edit_pending() {
            self.error = Some("applying edit · wait before consolidating clips".into());
            return;
        }
        self.prepare_group_selection(false, None);
        if !self.enqueue(Request::GroupClips {
            project_generation: self.project_generation,
            revision,
            clips,
        }) {
            self.retire_group_selection();
        }
    }

    pub(super) fn consolidate_audio(
        &mut self,
        clips: Vec<hex_project::ClipId>,
        range: Option<hex_project::TimeRange>,
    ) {
        self.prepare_group_selection(range.is_some(), None);
        if !self.start_consolidate_bounce(hex_project::BounceTarget::Consolidate { clips, range }) {
            self.retire_group_selection();
        }
    }

    fn consolidate_time_selection(&mut self) {
        let Some(range) = self.normalized_time_selection() else {
            self.error = Some("time selection no longer belongs to current tracks".into());
            return;
        };
        let Some(state) = self.state.as_ref() else {
            return;
        };
        let project = &state.project;
        let revision = state.revision;
        let Ok(left) = project.tempo_map().frame_to_beat(range.start()) else {
            self.error = Some("time selection beats are out of range".into());
            return;
        };
        let Ok(right) = project.tempo_map().frame_to_beat(range.end()) else {
            self.error = Some("time selection beats are out of range".into());
            return;
        };
        let mut audio_ids = Vec::new();
        let mut midi_ids = Vec::new();
        for &track_id in range.tracks() {
            let Some(track) = project.track(track_id) else {
                continue;
            };
            let track_audio: Vec<_> = track
                .clips()
                .iter()
                .filter(|clip| {
                    clip.start() < range.end()
                        && clip
                            .start()
                            .checked_add(clip.duration())
                            .is_some_and(|end| end > range.start())
                })
                .map(|clip| clip.id())
                .collect();
            let track_midi: Vec<_> = track
                .midi_clips()
                .iter()
                .filter(|clip| {
                    clip.start() < right
                        && clip
                            .start()
                            .raw()
                            .checked_add(clip.length().raw())
                            .is_some_and(|end| end > left.raw())
                })
                .map(|clip| clip.id())
                .collect();
            if !track_audio.is_empty() && !track_midi.is_empty() {
                self.error = Some("audio and midi cannot share one clip; select one kind".into());
                return;
            }
            audio_ids.extend(track_audio);
            midi_ids.extend(track_midi);
        }
        if !audio_ids.is_empty() && !midi_ids.is_empty() {
            self.error = Some("select audio or midi tracks separately to consolidate".into());
            return;
        }
        if !audio_ids.is_empty() {
            self.consolidate_audio(audio_ids, Some(range));
            return;
        }
        if !midi_ids.is_empty() {
            if self.edit_pending() {
                self.error = Some("applying edit · wait before consolidating clips".into());
                return;
            }
            // Use the same consolidation command as a direct clip selection.
            // The project decides whether the result retains a loop.
            let exact_single_midi = midi_ids.len() == 1
                && range.tracks().len() == 1
                && project.midi_clip(midi_ids[0]).is_some_and(|clip| {
                    clip.start() == left && clip.length().raw() == right.raw() - left.raw()
                });
            self.prepare_group_selection(!exact_single_midi, None);
            let request = if exact_single_midi {
                Request::GroupClips {
                    project_generation: self.project_generation,
                    revision,
                    clips: midi_ids,
                }
            } else {
                Request::GroupTimeRange {
                    project_generation: self.project_generation,
                    revision,
                    range,
                    mode: hex_project::TimeRangeGrouping::Existing,
                }
            };
            if !self.enqueue(request) {
                self.retire_group_selection();
            }
            return;
        }
        self.error = Some("select clips or a non-empty time range to consolidate".into());
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
#[path = "group_selection_ui_tests.rs"]
mod ui_tests;

// View-only selection receipts follow canonical clip births/removals. They never
// implement project history, and manual selection changes take precedence.
// Canonical history has a maximum of 128 entries, so older receipts can expire.
#[derive(Default)]
pub(super) struct SelectionHistory {
    pending: Option<PendingGroup>,
    receipts: std::collections::VecDeque<(hex_project::ClipId, Selection)>,
}
struct PendingGroup {
    receipt: super::pending_edit::Receipt,
    time_range: bool,
    before: Selection,
    // Only plain G can fall back. A bounce or Shift+G never retries.
    fallback_revision: Option<u64>,
}

fn group_refusal_requires_render(error: &str) -> bool {
    if let Some(reason) = error.strip_prefix("project edit failed: ") {
        return grouping_requires_render(reason);
    }
    // A retained group can exceed the engine's work budget even when
    // rendering the original selection is cheap. Preparation can report
    // the engine reason directly or wrap it in SessionError::Engine.
    error
        .strip_prefix("playback compile failed: ")
        .unwrap_or(error)
        == "grouped audio exceeds bounded aggregate source preparation work"
}

// The worker currently transports project refusals as text. Fail closed on
// unknown errors, stale selections, media failures and resource exhaustion.
pub(super) fn grouping_requires_render(reason: &str) -> bool {
    matches!(
        reason,
        "grouping overlapping audio crossfades is unsupported; keep the clips separate"
            | "grouping clips across tracks would change routing; select one track"
            | "grouped audio event limit reached"
            | "grouped audio source limit reached"
            | "long granular roots cannot yet be nested as retained audio sources"
            | "silent repeat gaps cannot yet be nested in grouped audio"
            | "long frame event timelines, plain reversals and plain pitch cannot be nested as retained audio sources"
            | "grouped audio event must not move its clip window"
            | "retained audio nesting limit reached"
            | "project retained audio root limit reached"
            | "grouped audio exceeds bounded preparation length"
            | "grouped audio event exceeds bounded preparation length"
            | "grouping non-contiguous audio events requires a frame or unplaced musical clip"
            | "grouping non-contiguous audio events on a warped looped or reversed clip is unsupported"
    )
}

#[derive(Clone)]
pub(super) struct Selection {
    track: Option<hex_project::TrackId>,
    primary: Option<hex_project::ClipId>,
    clips: super::clip_selection::ClipSelection,
    ids: Vec<hex_project::ClipId>,
    time: Option<super::time_selection::TimeSelection>,
}
impl Selection {
    fn capture(view: &EditorView) -> Self {
        Self {
            track: view.selected_track,
            primary: view.selected_clip,
            clips: view.interaction.clip_selection.clone(),
            ids: view.selected_clip_ids(),
            time: view.interaction.time_selection,
        }
    }
    fn matches(&self, view: &EditorView) -> bool {
        self.track == view.selected_track
            && self.primary == view.selected_clip
            && self.time == view.interaction.time_selection
            && self.ids == view.selected_clip_ids()
    }
    fn install(self, view: &mut EditorView) {
        view.selected_track = self.track;
        view.selected_clip = self.primary;
        view.interaction.clip_selection = self.clips;
        view.interaction.time_selection = self.time;
    }
}
impl EditorView {
    fn prepare_group_selection(&mut self, time_range: bool, fallback_revision: Option<u64>) {
        self.timeline_nav.group_selection_history.pending = Some(PendingGroup {
            receipt: super::pending_edit::Receipt::new(self.project_generation),
            time_range,
            before: Selection::capture(self),
            fallback_revision,
        });
    }
    pub(super) fn pending_group_selection_matches(&self, request: &Request) -> bool {
        self.timeline_nav
            .group_selection_history
            .pending
            .as_ref()
            .is_some_and(|pending| {
                pending.receipt.is_queued()
                    && matches!(
                        (pending.time_range, request),
                        (true, Request::GroupTimeRange { .. })
                            | (false, Request::GroupClips { .. })
                            | (
                                true,
                                Request::BounceArrangement {
                                    target: hex_project::BounceTarget::Consolidate {
                                        range: Some(_),
                                        ..
                                    },
                                    ..
                                }
                            )
                            | (
                                false,
                                Request::BounceArrangement {
                                    target: hex_project::BounceTarget::Consolidate {
                                        range: None,
                                        ..
                                    },
                                    ..
                                }
                            )
                    )
            })
    }
    pub(super) fn group_selection_submitted(&mut self) {
        if let Some(pending) = &mut self.timeline_nav.group_selection_history.pending {
            pending.receipt.submitted(self.worker_requests_pending);
        }
    }
    pub(super) fn retire_group_selection(&mut self) {
        self.timeline_nav.group_selection_history.pending = None;
    }
    /// Return the original selection only for a refused plain group. The
    /// caller must finish installing this response before starting a bounce.
    pub(super) fn reconcile_group_selection(
        &mut self,
        event: &hex_session::service::Event,
    ) -> Option<Selection> {
        if event.project_replaced {
            self.timeline_nav.group_selection_history = SelectionHistory::default();
            return None;
        }
        if let Some(pending) = &mut self.timeline_nav.group_selection_history.pending {
            let disposition = pending.receipt.observe(
                self.project_generation,
                event.project_replaced,
                event.request_complete,
            );
            if disposition != super::pending_edit::Disposition::Waiting {
                let PendingGroup {
                    before,
                    fallback_revision,
                    time_range,
                    ..
                } = self.timeline_nav.group_selection_history.pending.take()?;
                if disposition == super::pending_edit::Disposition::Terminal
                    && fallback_revision == Some(event.state.revision)
                    && event.created.is_none()
                    && event
                        .error
                        .as_deref()
                        .is_some_and(group_refusal_requires_render)
                    && (time_range
                        || before
                            .ids
                            .iter()
                            .all(|id| event.state.project.clip(*id).is_some()))
                {
                    return Some(before);
                }
                if disposition == super::pending_edit::Disposition::Terminal
                    && event.error.is_none()
                    && let Some(hex_project::Created::Clip(result)) = event.created
                    && !before.ids.contains(&result)
                {
                    let receipts = &mut self.timeline_nav.group_selection_history.receipts;
                    if receipts.len() == 128 {
                        receipts.pop_front();
                    }
                    receipts.push_back((result, before));
                }
                return None;
            }
        }
        let old = self.state.as_ref()?;
        if old.revision == event.state.revision {
            return None;
        }
        let project = &event.state.project;
        let selection = self
            .timeline_nav
            .group_selection_history
            .receipts
            .iter()
            .rev()
            .find_map(|(result, before)| {
                let has_clip = |project: &hex_project::Project, id| {
                    project.clip(id).is_some() || project.midi_clip(id).is_some()
                };
                let was_present = has_clip(&old.project, *result);
                let present = has_clip(project, *result);
                if was_present
                    && !present
                    && self.selected_clip == Some(*result)
                    && self.selected_clip_ids() == [*result]
                    && self.interaction.time_selection == before.time
                    && before.ids.iter().all(|id| has_clip(project, *id))
                {
                    Some(before.clone())
                } else if !was_present && present && before.matches(self) {
                    let track = project
                        .tracks()
                        .iter()
                        .find(|t| {
                            t.clips().iter().any(|c| c.id() == *result)
                                || t.midi_clips().iter().any(|c| c.id() == *result)
                        })?
                        .id();
                    let mut after = before.clone();
                    after.track = Some(track);
                    after.primary = Some(*result);
                    after.clips.only(track, *result);
                    after.ids = vec![*result];
                    Some(after)
                } else {
                    None
                }
            });
        if let Some(selection) = selection {
            selection.install(self);
        }
        None
    }
}
