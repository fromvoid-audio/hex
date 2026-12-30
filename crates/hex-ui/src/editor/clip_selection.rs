//! Whole Arrangement clip membership; time selections keep their separate owner.
use super::EditorView;
use gpui::{Context, Modifiers, Window};
use hex_project::{ClipId, Project, TrackId};
use std::collections::BTreeSet;

#[derive(Clone, Default)]
pub(super) struct ClipSelection {
    members: BTreeSet<ClipId>,
    anchor: Option<(TrackId, ClipId)>,
    scope: Option<(u64, u64)>,
    pub(super) epoch: u64,
}
impl ClipSelection {
    pub(super) fn contains(&self, clip: ClipId) -> bool {
        self.members.contains(&clip)
    }
    pub(super) fn only(&mut self, track: TrackId, clip: ClipId) {
        self.apply_members(BTreeSet::from([clip]));
        self.anchor = Some((track, clip));
    }
    fn apply_members(&mut self, members: BTreeSet<ClipId>) {
        if self.members != members {
            self.members = members;
            self.epoch = self.epoch.wrapping_add(1);
        }
    }
    /// Every result is one continuous run of clips. Returns false when
    /// removing `clip` would open a gap, which leaves the members alone.
    fn select(
        &mut self,
        project: &Project,
        track: TrackId,
        clip: ClipId,
        modifiers: Modifiers,
        track_visible: impl Fn(TrackId) -> bool,
    ) -> bool {
        let intent = hex_widgets::RectangleSelectionPolicy::Range.intent(modifiers);
        if let hex_widgets::RectangleSelection::Range { additive } = intent
            && let Some((anchor_track, anchor_clip)) = self.anchor
        {
            if anchor_track == track {
                let ordered = ordered_clips(project, track);
                if let Some(a) = ordered.iter().position(|id| *id == anchor_clip)
                    && let Some(b) = ordered.iter().position(|id| *id == clip)
                {
                    let mut members = if additive {
                        self.members.clone()
                    } else {
                        BTreeSet::new()
                    };
                    members.extend(&ordered[a.min(b)..=a.max(b)]);
                    self.apply_members(continuous_run(project, &members, track_visible));
                    return true;
                }
            } else if let Some(range_members) = multi_track_clip_range(
                project,
                anchor_track,
                anchor_clip,
                track,
                clip,
                &track_visible,
            ) {
                let mut members = if additive {
                    self.members.clone()
                } else {
                    BTreeSet::new()
                };
                members.extend(range_members);
                self.apply_members(continuous_run(project, &members, track_visible));
                return true;
            }
        }
        if matches!(
            intent,
            hex_widgets::RectangleSelection::Toggle
                | hex_widgets::RectangleSelection::Range { additive: true }
        ) {
            let mut members = self.members.clone();
            if members.remove(&clip) {
                if continuous_run(project, &members, track_visible).contains(&clip) {
                    return false;
                }
            } else {
                members.insert(clip);
                members = continuous_run(project, &members, track_visible);
            }
            self.apply_members(members);
            self.anchor = Some((track, clip));
        } else {
            self.only(track, clip);
        }
        true
    }
    fn reconcile(&mut self, project: &Project, generation: u64, revision: u64) {
        if self.scope == Some((generation, revision)) {
            return;
        }
        if self.scope.is_some_and(|(old, _)| old != generation) {
            self.apply_members(BTreeSet::new());
            self.anchor = None;
        }
        self.scope = Some((generation, revision));
        if self.members.is_empty() && self.anchor.is_none() {
            return;
        }
        let anchor_id = self.anchor.take().map(|(_, clip)| clip);
        let mut members = BTreeSet::new();
        for track in project.tracks() {
            for id in track
                .clips()
                .iter()
                .map(|clip| clip.id())
                .chain(track.midi_clips().iter().map(|clip| clip.id()))
            {
                if self.members.contains(&id) {
                    members.insert(id);
                }
                if Some(id) == anchor_id {
                    self.anchor = Some((track.id(), id));
                }
            }
            if members.len() == self.members.len() && (anchor_id.is_none() || self.anchor.is_some())
            {
                break;
            }
        }
        self.apply_members(members);
    }
}
fn ordered_clips(project: &Project, track: TrackId) -> Vec<ClipId> {
    let Some(track) = project.track(track) else {
        return Vec::new();
    };
    let mut clips = track
        .clips()
        .iter()
        .map(|c| (c.start(), c.id()))
        .chain(track.midi_clips().iter().filter_map(|c| {
            project
                .tempo_map()
                .beat_to_frame(c.start())
                .ok()
                .map(|frame| (frame, c.id()))
        }))
        .collect::<Vec<_>>();
    clips.sort_unstable();
    clips.into_iter().map(|(_, id)| id).collect()
}

pub(super) fn midi_clip_frame_span(
    project: &Project,
    midi: &hex_project::MidiClip,
) -> Option<(u64, u64)> {
    let start = project.tempo_map().beat_to_frame(midi.start()).ok()?;
    let end_raw = midi.start().raw().checked_add(midi.length().raw())?;
    let end = project
        .tempo_map()
        .beat_to_frame(hex_project::BeatTime::from_raw(end_raw))
        .ok()?;
    Some((start, end.max(start)))
}

fn clip_frame_span(
    project: &Project,
    track: &hex_project::Track,
    clip: ClipId,
) -> Option<(u64, u64)> {
    if let Some(audio) = track.clips().iter().find(|c| c.id() == clip) {
        return Some((
            audio.start(),
            audio.start().saturating_add(audio.duration()),
        ));
    }
    let midi = track.midi_clips().iter().find(|c| c.id() == clip)?;
    midi_clip_frame_span(project, midi)
}

/// `members` with every visible clip between them, across time and tracks.
/// Empty time between neighbours is not a gap.
fn continuous_run(
    project: &Project,
    members: &BTreeSet<ClipId>,
    track_visible: impl Fn(TrackId) -> bool,
) -> BTreeSet<ClipId> {
    let spans = |track: &hex_project::Track| -> Vec<(ClipId, u64, u64)> {
        let audio = track.clips().iter().map(|clip| {
            let end = clip.start().saturating_add(clip.duration());
            (clip.id(), clip.start(), end)
        });
        let midi = track.midi_clips().iter().filter_map(|clip| {
            let (start, end) = midi_clip_frame_span(project, clip)?;
            Some((clip.id(), start, end))
        });
        audio.chain(midi).collect()
    };
    let mut run = members.clone();
    let mut rows = None;
    let (mut from, mut to) = (u64::MAX, 0);
    for (row, track) in project.tracks().iter().enumerate() {
        for (id, start, end) in spans(track) {
            if members.contains(&id) {
                rows = Some((rows.map_or(row, |(first, _)| first), row));
                (from, to) = (from.min(start), to.max(end));
            }
        }
    }
    let Some((first, last)) = rows else {
        return run;
    };
    for track in &project.tracks()[first..=last] {
        if track_visible(track.id()) {
            let between = spans(track)
                .into_iter()
                .filter(|&(_, start, end)| start < to && end > from);
            run.extend(between.map(|(id, _, _)| id));
        }
    }
    run
}

/// Select every clip (audio or MIDI) inside the 2D track × timeline bounding
/// rectangle spanned by `(anchor_track, anchor_clip)` and `(target_track, target_clip)`,
/// skipping tracks hidden by collapsed groups or active Arrangement filters.
fn multi_track_clip_range(
    project: &Project,
    anchor_track: TrackId,
    anchor_clip: ClipId,
    target_track: TrackId,
    target_clip: ClipId,
    track_visible: impl Fn(TrackId) -> bool,
) -> Option<Vec<ClipId>> {
    let tracks = project.tracks();
    let a_idx = tracks.iter().position(|t| t.id() == anchor_track)?;
    let b_idx = tracks.iter().position(|t| t.id() == target_track)?;
    let (a_start, a_end) = clip_frame_span(project, &tracks[a_idx], anchor_clip)?;
    let (b_start, b_end) = clip_frame_span(project, &tracks[b_idx], target_clip)?;
    let time_min = a_start.min(b_start);
    let time_max = a_end.max(b_end);
    let mut selected = Vec::new();
    for track in &tracks[a_idx.min(b_idx)..=a_idx.max(b_idx)] {
        if !track_visible(track.id()) {
            continue;
        }
        for c in track.clips() {
            let start = c.start();
            let end = start.saturating_add(c.duration());
            if c.id() == anchor_clip
                || c.id() == target_clip
                || (start < time_max && end > time_min)
            {
                selected.push(c.id());
            }
        }
        for c in track.midi_clips() {
            if c.id() == anchor_clip
                || c.id() == target_clip
                || midi_clip_frame_span(project, c)
                    .is_some_and(|(start, end)| start < time_max && end > time_min)
            {
                selected.push(c.id());
            }
        }
    }
    Some(selected)
}
impl EditorView {
    pub(super) fn select_all_clips_on_primary_track(&mut self, window: &Window) -> bool {
        if self.mode != super::EditorMode::Arrangement || !self.focus.is_focused(window) {
            return false;
        }
        let Some((track_id, primary)) = self.selected() else {
            return false;
        };
        let Some(state) = self.state.as_ref() else {
            return false;
        };
        let Some(track) = state.project.track(track_id) else {
            return false;
        };
        let members: BTreeSet<_> = track
            .clips()
            .iter()
            .map(|clip| clip.id())
            .chain(track.midi_clips().iter().map(|clip| clip.id()))
            .collect();
        if !members.contains(&primary) {
            return false;
        }

        let revision = state.revision;
        self.advance_selection_intent();
        self.replace_whole_clip_selection((track_id, primary), members, revision);
        true
    }

    /// Convert a range to whole clips, including clips that cross either edge.
    pub(super) fn select_clips_overlapping_time_range(
        &mut self,
        range: &hex_project::TimeRange,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some((track, clip, members)) = self.clips_overlapping_time_range(range) else {
            return false;
        };
        let Some(state) = self.state.as_ref() else {
            return false;
        };
        let revision = state.revision;
        if !self.set_selected_clip(track, clip, window, cx) {
            return false;
        }
        self.replace_whole_clip_selection((track, clip), members, revision);
        self.interaction.suppress_cursor_click = false;
        self.fit_clip_editor_to_selected_clip();
        true
    }

    /// Resolve whole clips without converting or clearing the time selection.
    pub(super) fn clips_overlapping_time_range(
        &self,
        range: &hex_project::TimeRange,
    ) -> Option<(TrackId, ClipId, BTreeSet<ClipId>)> {
        let project = &self.state.as_ref()?.project;
        let mut members = BTreeSet::new();
        let mut primary = None;
        for &track_id in range.tracks() {
            if !self.arrangement_track_visible(track_id) {
                continue;
            }
            let Some(track) = project.track(track_id) else {
                continue;
            };
            let audio = track.clips().iter().map(|clip| {
                (
                    clip.start(),
                    clip.start().saturating_add(clip.duration()),
                    clip.id(),
                )
            });
            let midi = track.midi_clips().iter().filter_map(|clip| {
                let (start, end) = midi_clip_frame_span(project, clip)?;
                Some((start, end, clip.id()))
            });
            let first = audio
                .chain(midi)
                .filter(|&(start, end, _)| {
                    start < end && start < range.end() && end > range.start()
                })
                .map(|(start, _, id)| {
                    members.insert(id);
                    (start, id)
                })
                .min();
            if let Some((_, id)) = first {
                primary.get_or_insert((track_id, id));
            }
        }
        let (track, clip) = primary?;
        Some((track, clip, members))
    }

    fn replace_whole_clip_selection(
        &mut self,
        primary: (TrackId, ClipId),
        members: BTreeSet<ClipId>,
        revision: u64,
    ) {
        self.cancel_duplicate_chain();
        self.clear_ranges_for_clip_selection();
        let selection = &mut self.interaction.clip_selection;
        selection.apply_members(members);
        selection.anchor = Some(primary);
        selection.scope = Some((self.project_generation, revision));
        self.update_clip_selection_status();
    }

    /// Select only actual committed copy births, never the integer ID range.
    pub(super) fn select_copied_group(
        &mut self,
        first: ClipId,
        last: ClipId,
        count: usize,
    ) -> bool {
        let Some(state) = &self.state else {
            return false;
        };
        let mut members = BTreeSet::new();
        let mut primary = None;
        for track in state.project.tracks() {
            for id in track
                .clips()
                .iter()
                .map(|c| c.id())
                .chain(track.midi_clips().iter().map(|c| c.id()))
                .filter(|id| *id >= first && *id <= last)
            {
                members.insert(id);
                if id == first {
                    primary = Some((track.id(), id));
                }
            }
        }
        if members.len() != count || !members.contains(&last) {
            return false;
        }
        let Some((track, clip)) = primary else {
            return false;
        };
        self.interaction.clip_selection.apply_members(members);
        self.interaction.clip_selection.anchor = Some((track, clip));
        self.interaction.clip_selection.scope = Some((self.project_generation, state.revision));
        self.selected_track = Some(track);
        self.selected_clip = Some(clip);
        self.midi_editor.selection.clear();
        self.midi_editor.note_gesture = None;
        self.midi_editor.group_gesture = None;
        self.midi_editor.piano_beat_start = 0;
        self.midi_editor.hit_cycle = None;
        true
    }
    pub(super) fn clip_cut_submitted(&mut self) {
        let mut receipt = super::pending_edit::Receipt::new(self.project_generation);
        if receipt.submitted(self.worker_requests_pending) {
            self.pending_edits.submitted_clip_cuts.push(receipt);
        }
    }

    pub(super) fn observe_clip_cuts(&mut self, event: &hex_session::service::Event) -> bool {
        use super::pending_edit::Disposition;
        let mut completed = false;
        self.pending_edits
            .submitted_clip_cuts
            .retain_mut(|receipt| {
                match receipt.observe(
                    self.project_generation,
                    event.project_replaced,
                    event.request_complete,
                ) {
                    Disposition::Waiting => true,
                    Disposition::Invalidated => false,
                    Disposition::Terminal => {
                        completed = true;
                        false
                    }
                }
            });
        completed
    }

    /// When a cut removes the primary, keep only surviving members of the user's
    /// current selection. Ordinary reconciliation otherwise picks a neighboring clip.
    pub(super) fn surviving_cut_selection(
        &mut self,
        project: &Project,
        revision: u64,
    ) -> Option<ClipId> {
        self.interaction
            .clip_selection
            .reconcile(project, self.project_generation, revision);
        self.interaction.clip_selection.members.first().copied()
    }

    pub(super) fn reconcile_clip_selection(&mut self) {
        // A lane/header focus change clears the visible clip selection. A later
        // additive click must not resurrect those now invisible members.
        if self.selected_clip.is_none() {
            self.interaction
                .clip_selection
                .apply_members(BTreeSet::new());
            self.interaction.clip_selection.anchor = None;
        }
        if let Some(state) = &self.state {
            self.interaction.clip_selection.reconcile(
                &state.project,
                self.project_generation,
                state.revision,
            );
        }
    }
    pub(super) fn clip_is_selected(&self, clip: ClipId) -> bool {
        self.selected_clip == Some(clip)
            || self.selected_clip.is_some_and(|primary| {
                self.interaction.clip_selection.members.contains(&primary)
                    && self.interaction.clip_selection.members.contains(&clip)
            })
    }
    fn selected_group_members(&self) -> Option<&BTreeSet<ClipId>> {
        let primary = self.selected_clip?;
        let members = &self.interaction.clip_selection.members;
        members.contains(&primary).then_some(members)
    }

    pub(super) fn selected_clip_ids(&self) -> Vec<ClipId> {
        if let Some(members) = self.selected_group_members() {
            members.iter().copied().collect()
        } else {
            self.selected_clip.into_iter().collect()
        }
    }

    pub(super) fn selected_clip_count(&self) -> usize {
        self.selected_group_members()
            .map_or(usize::from(self.selected_clip.is_some()), BTreeSet::len)
    }

    /// Returns whether `track` contains at least one currently selected clip.
    /// Single-clip anchored selections resolve in O(1) so unselected tracks
    /// keep their sub-pixel Arrangement LOD fast path active.
    pub(super) fn track_has_selected_clip(&self, track: &hex_project::Track) -> bool {
        let Some(primary) = self.selected_clip else {
            return false;
        };
        let track_id = track.id();
        let single_primary = !self.interaction.clip_selection.members.contains(&primary)
            || self.interaction.clip_selection.members.len() == 1;
        if single_primary {
            if let Some((anchor_track, anchor_clip)) = self.interaction.clip_selection.anchor
                && anchor_clip == primary
            {
                return anchor_track == track_id;
            }
            return track.clips().iter().any(|c| c.id() == primary)
                || track.midi_clips().iter().any(|c| c.id() == primary);
        }
        track
            .clips()
            .iter()
            .any(|c| self.interaction.clip_selection.members.contains(&c.id()))
            || track
                .midi_clips()
                .iter()
                .any(|c| self.interaction.clip_selection.members.contains(&c.id()))
    }
    pub(super) fn select_clip_header(
        &mut self,
        track: TrackId,
        clip: ClipId,
        modifiers: Modifiers,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.reconcile_clip_selection();
        let mut selection = self.interaction.clip_selection.clone();
        let held = selection.members.clone();
        if !self.set_selected_clip(track, clip, window, cx) {
            return;
        }
        self.clear_ranges_for_clip_selection();
        let mut next_focus = None;
        let mut kept_whole = false;
        if let Some(state) = &self.state {
            kept_whole = !selection.select(&state.project, track, clip, modifiers, |id| {
                self.mode != super::EditorMode::Arrangement || self.arrangement_track_visible(id)
            });
            if (self.timeline_nav.arrangement_focus.projection.enabled
                || self.timeline_nav.arrangement_focus.projection.filtering())
                && self.mode == super::EditorMode::Arrangement
            {
                selection.apply_members(
                    selection
                        .members
                        .iter()
                        .copied()
                        .filter(|id| {
                            (!modifiers.shift && (*id == clip || held.contains(id)))
                                || self.arrangement_clip_visible(*id)
                        })
                        .collect(),
                );
            }
            if !selection.members.contains(&clip) {
                self.selected_clip = None;
                if let Some(primary) = selection.members.iter().next_back().copied() {
                    next_focus = state
                        .project
                        .tracks()
                        .iter()
                        .find(|t| {
                            t.clips().iter().any(|c| c.id() == primary)
                                || t.midi_clips().iter().any(|c| c.id() == primary)
                        })
                        .map(|t| (t.id(), primary));
                }
            }
        }
        if let Some((owner, primary)) = next_focus {
            self.set_selected_clip(owner, primary, window, cx);
        }
        self.interaction.clip_selection = selection;
        self.fit_clip_editor_to_selected_clip();
        self.update_clip_selection_status();
        if kept_whole {
            self.status = "selected clips stay connected · deselect from either end".into();
        }
        cx.notify();
    }

    fn clear_ranges_for_clip_selection(&mut self) {
        self.clear_automation_range();
        self.interaction.time_selection = None;
        self.interaction.edit_cursor_in_selected_clip = None;
        self.interaction.loop_start_over_clip = None;
        self.interaction.time_selection_project_scope = false;
    }

    fn update_clip_selection_status(&mut self) {
        let count = self.selected_clip_count();
        self.status = if count == 1 {
            "1 clip selected".into()
        } else {
            format!("{count} clips selected")
        };
    }
}

#[cfg(test)]
#[path = "clip_selection_test_fixture.rs"]
mod test_fixture;

#[cfg(all(test, not(feature = "ui-test-support")))]
#[path = "clip_selection_unit_tests.rs"]
mod unit_tests;

#[cfg(all(test, feature = "ui-test-support"))]
mod tests {
    use super::test_fixture::fixture;
    use super::*;
    use gpui::{MouseButton, TestAppContext, VisualTestContext};
    use std::sync::Arc;

    fn window(
        cx: &mut TestAppContext,
        project: Project,
    ) -> (gpui::AnyWindowHandle, gpui::Entity<EditorView>) {
        let asset = project.tracks()[0].clips()[0].asset();
        let media = std::collections::BTreeMap::from([(
            asset,
            hex_engine::Audio::new(48_000, vec![[0.0; 2]; 96_000]).unwrap(),
        )]);
        let (_, preview) = hex_engine::compile::project_with_midi_preview(&project, &media)
            .expect("real prepared mixed-clip preview");
        super::super::clip_drag_ui_test::editor_window(cx, project, Arc::new(preview))
    }

    fn click(visual: &mut VisualTestContext, clip: ClipId, modifiers: Modifiers) {
        let selector = Box::leak(format!("clip-name-{}", clip.value()).into_boxed_str());
        let bounds = visual.debug_bounds(selector).expect("rendered clip header");
        visual.simulate_mouse_down(bounds.center(), MouseButton::Left, modifiers);
        visual.simulate_mouse_up(bounds.center(), MouseButton::Left, modifiers);
        visual.run_until_parked();
    }
    fn selected(
        editor: &gpui::Entity<EditorView>,
        visual: &mut VisualTestContext,
    ) -> BTreeSet<ClipId> {
        let (members, paints) = editor.read_with(&*visual, |view, cx| {
            let active_theme = crate::theme::ActiveTheme::get(cx);
            let members = view
                .selected_clip_ids()
                .into_iter()
                .collect::<BTreeSet<_>>();
            let mut paints = Vec::new();
            for track in view.state.as_ref().unwrap().project.tracks() {
                for (id, flavor, prefix) in track
                    .clips()
                    .iter()
                    .map(|c| (c.id(), c.flavor(), "clip-visual"))
                    .chain(
                        track
                            .midi_clips()
                            .iter()
                            .map(|c| (c.id(), c.flavor(), "midi-clip-visual")),
                    )
                {
                    paints.push((
                        id,
                        prefix,
                        crate::theme::arrangement_clip_body_fill(
                            crate::theme::clip_fill(active_theme, track.color(), flavor, false),
                            members.contains(&id),
                        ),
                    ));
                }
            }
            (members, paints)
        });
        for (id, prefix, fill) in paints {
            let selector: &'static str =
                Box::leak(format!("{prefix}-{}", id.value()).into_boxed_str());
            assert_eq!(
                visual.rendered_background(selector),
                Some(gpui::rgb(fill).into()),
                "actual audio/MIDI selected paint for {id:?}"
            );
        }
        members
    }
    #[gpui::test]
    fn selected_clips_above_and_below_the_virtual_rows(cx: &mut TestAppContext) {
        use hex_project::{Command, Editor, TrackCommand};
        let (project, clips, other) = fixture();
        let mut model = Editor::new(project, 1).unwrap();
        let last = model.project().tracks()[1].id();
        for index in 0..28 {
            model
                .execute(Command::from(TrackCommand::InsertTrack {
                    name: format!("space {index}"),
                    before_track: Some(last),
                }))
                .unwrap();
        }
        let (handle, editor) = window(cx, model.project().clone());
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();
        click(&mut visual, clips[0], Modifiers::default());
        let scroll = |visual: &mut VisualTestContext, row| {
            editor.update(visual, |view, cx| {
                view.tracks
                    .scroll
                    .scroll_to_item(row, gpui::ScrollStrategy::Top);
                cx.notify();
            });
            visual.run_until_parked();
        };
        scroll(&mut visual, 29);
        assert!(visual.debug_bounds("clips-selection-above").is_some());
        click(&mut visual, other, Modifiers::default());
        assert!(visual.debug_bounds("clips-selection-above").is_none());
        scroll(&mut visual, 0);
        assert!(visual.debug_bounds("clips-selection-below").is_some());
        scroll(&mut visual, 29);
        assert!(visual.debug_bounds("clips-selection-below").is_none());
    }

    #[gpui::test]
    fn cmd_a_selects_audio_and_midi_clips_on_the_primary_clips_track(cx: &mut TestAppContext) {
        cx.update(super::super::bind_editor_keys);
        let (project, clips, other) = fixture();
        let original = project.clone();
        let (handle, editor) = window(cx, project);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();

        click(&mut visual, other, Modifiers::default());
        let primary = clips[1];
        click(
            &mut visual,
            primary,
            Modifiers {
                platform: true,
                ..Modifiers::default()
            },
        );
        assert_eq!(
            selected(&editor, &mut visual),
            BTreeSet::from([clips[0], other, primary])
        );

        visual.simulate_keystrokes("cmd-a");
        visual.run_until_parked();
        assert_eq!(selected(&editor, &mut visual), clips.into_iter().collect());
        editor.read_with(&visual, |view, _| {
            assert_eq!(view.selected_clip(), Some(primary));
            assert_eq!(view.status, "5 clips selected");
            assert_eq!(view.state.as_ref().unwrap().project.as_ref(), &original);
        });
        editor.update(&mut visual, |view, cx| {
            view.viewport = Some(crate::editor::viewport::Viewport {
                start: 60_000,
                length: 60_000,
            });
            cx.notify();
        });
        visual.run_until_parked();
        assert!(visual.debug_bounds("clips-selection-left").is_some());
        assert!(visual.debug_bounds("clips-selection-right").is_some());
        assert!(visual.debug_bounds("clips-selection-above").is_none());
        assert!(visual.debug_bounds("clips-selection-below").is_none());
        editor.update(&mut visual, |view, cx| {
            view.fit_timeline();
            cx.notify();
        });
        visual.run_until_parked();
        assert!(visual.debug_bounds("clips-selection-left").is_none());
        assert!(visual.debug_bounds("clips-selection-right").is_none());
    }

    #[gpui::test]
    fn shift_header_click_selects_five_mixed_clips_and_keeps_reverse_repeated_anchor(
        cx: &mut TestAppContext,
    ) {
        let (project, clips, _) = fixture();
        let original = project.clone();
        let (handle, editor) = window(cx, project);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();
        let shift = Modifiers {
            shift: true,
            ..Modifiers::default()
        };
        click(&mut visual, clips[0], Modifiers::default());
        click(&mut visual, clips[4], shift);
        assert_eq!(
            selected(&editor, &mut visual),
            clips.iter().copied().collect()
        );
        click(&mut visual, clips[2], shift);
        assert_eq!(
            selected(&editor, &mut visual),
            clips[..=2].iter().copied().collect()
        );
        click(&mut visual, clips[4], Modifiers::default());
        click(&mut visual, clips[0], shift);
        assert_eq!(
            selected(&editor, &mut visual),
            clips.iter().copied().collect()
        );
        click(&mut visual, clips[2], shift);
        assert_eq!(
            selected(&editor, &mut visual),
            clips[2..].iter().copied().collect()
        );
        editor.read_with(&visual, |view, _| {
            assert_eq!(view.state.as_ref().unwrap().project.as_ref(), &original);
            assert!(view.test_probes.last_enqueued_edit.is_none());
            assert!(
                view.interaction.active_clip_drag.is_none()
                    && view.interaction.time_selection_gesture.is_none()
            );
        });
    }
    #[gpui::test]
    fn additive_clip_clicks_toggle_members_and_shift_on_other_track_selects_multitrack_range(
        cx: &mut TestAppContext,
    ) {
        let (project, clips, other) = fixture();
        let target = project.tracks()[1].id();
        let (handle, editor) = window(cx, project);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();
        let command = Modifiers {
            platform: true,
            ..Modifiers::default()
        };
        let shift = Modifiers {
            shift: true,
            ..Modifiers::default()
        };
        click(&mut visual, clips[1], Modifiers::default());
        editor.read_with(&visual, |view, _| {
            assert_eq!(view.status, "1 clip selected")
        });
        // Command-click fills in the clips between, so no gap can form.
        click(&mut visual, clips[4], command);
        editor.read_with(&visual, |view, _| {
            assert_eq!(view.status, "4 clips selected")
        });
        let run = BTreeSet::from([clips[1], clips[2], clips[3], clips[4]]);
        assert_eq!(selected(&editor, &mut visual), run);
        click(
            &mut visual,
            clips[2],
            Modifiers {
                shift: true,
                ..command
            },
        );
        assert_eq!(
            selected(&editor, &mut visual),
            clips[1..].iter().copied().collect()
        );
        // Removing a clip from the middle would open a gap; an end may go.
        click(&mut visual, clips[2], command);
        assert_eq!(selected(&editor, &mut visual), run);
        editor.read_with(&visual, |view, _| {
            assert!(view.status.contains("stay connected"), "{}", view.status)
        });
        click(&mut visual, clips[1], command);
        assert_eq!(
            selected(&editor, &mut visual),
            BTreeSet::from([clips[2], clips[3], clips[4]])
        );
        click(&mut visual, clips[2], Modifiers::default());
        // Anchor is now clips[2] on track 0 ([72_000, 96_000)); Shift+clicking `other`
        // ([0, 24_000) on track 1) selects the 2D multi-track rectangle [0, 96_000) across both tracks.
        click(&mut visual, other, shift);
        assert_eq!(
            selected(&editor, &mut visual),
            BTreeSet::from([clips[0], clips[1], clips[2], other])
        );
        // Repeated Shift+click back on clips[0] keeps the anchor on clips[2] and shrinks to track 0.
        click(&mut visual, clips[0], shift);
        assert_eq!(
            selected(&editor, &mut visual),
            BTreeSet::from([clips[0], clips[1], clips[2]])
        );
        // Plain click on `other` followed by Command+click clears selection cleanly.
        click(&mut visual, other, Modifiers::default());
        assert_eq!(selected(&editor, &mut visual), BTreeSet::from([other]));
        click(&mut visual, other, command);
        assert!(selected(&editor, &mut visual).is_empty());
        editor.read_with(&visual, |view, _| {
            assert_eq!(view.status, "0 clips selected")
        });
        click(&mut visual, clips[0], Modifiers::default());
        click(&mut visual, clips[4], shift);
        let lane = visual
            .debug_bounds(Box::leak(
                format!("arrangement-lane-{}", target.value()).into_boxed_str(),
            ))
            .unwrap();
        let blank = gpui::point(
            lane.right() - gpui::px(12.0),
            lane.bottom() - gpui::px(10.0),
        );
        visual.simulate_mouse_down(blank, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_up(blank, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        assert!(selected(&editor, &mut visual).is_empty());
        click(&mut visual, other, command);
        assert_eq!(selected(&editor, &mut visual), BTreeSet::from([other]));
    }
    #[gpui::test]
    fn same_primary_membership_change_repaints_retained_audio_and_midi(cx: &mut TestAppContext) {
        let (project, clips, _) = fixture();
        let (handle, editor) = window(cx, project);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();
        click(&mut visual, clips[0], Modifiers::default());
        click(
            &mut visual,
            clips[4],
            Modifiers {
                shift: true,
                ..Modifiers::default()
            },
        );
        assert_eq!(
            selected(&editor, &mut visual),
            clips.iter().copied().collect()
        );
        let primary = editor.read_with(&visual, |view, _| view.selected_clip);
        click(
            &mut visual,
            clips[0],
            Modifiers {
                platform: true,
                ..Modifiers::default()
            },
        );
        assert_eq!(
            editor.read_with(&visual, |view, _| view.selected_clip),
            primary
        );
        assert_eq!(
            selected(&editor, &mut visual),
            clips[1..].iter().copied().collect()
        );
    }
    #[gpui::test]
    fn track_has_selected_clip_scopes_selection_per_track(cx: &mut TestAppContext) {
        let (project, clips, other) = fixture();
        let clips_track = project.tracks()[0].id();
        let other_track = project.tracks()[1].id();
        let (handle, editor) = window(cx, project);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();

        // Selecting a single clip on clips_track only disables LOD on clips_track.
        click(&mut visual, clips[0], Modifiers::default());
        editor.read_with(&visual, |view, _| {
            let p = &view.state.as_ref().unwrap().project;
            assert!(view.track_has_selected_clip(p.track(clips_track).unwrap()));
            assert!(!view.track_has_selected_clip(p.track(other_track).unwrap()));
        });

        // Additive selection on other_track marks both tracks; toggling off restores per-track scope.
        let command = Modifiers {
            platform: true,
            ..Modifiers::default()
        };
        click(&mut visual, other, command);
        editor.read_with(&visual, |view, _| {
            let p = &view.state.as_ref().unwrap().project;
            assert!(view.track_has_selected_clip(p.track(clips_track).unwrap()));
            assert!(view.track_has_selected_clip(p.track(other_track).unwrap()));
        });
        editor.update(&mut visual, |view, _| {
            assert_eq!(view.selected_clip_count(), 2);
            let primary = view.selected_clip;
            view.selected_clip = Some(clips[1]);
            assert_eq!(view.selected_clip_ids(), vec![clips[1]]);
            assert_eq!(view.selected_clip_count(), 1);
            view.selected_clip = None;
            assert_eq!(view.selected_clip_count(), 0);
            view.selected_clip = primary;
        });
        click(&mut visual, clips[0], command);
        editor.read_with(&visual, |view, _| {
            let p = &view.state.as_ref().unwrap().project;
            assert!(!view.track_has_selected_clip(p.track(clips_track).unwrap()));
            assert!(view.track_has_selected_clip(p.track(other_track).unwrap()));
        });
        // Clearing all clips keeps LOD enabled on both tracks.
        click(&mut visual, other, command);
        editor.read_with(&visual, |view, _| {
            let p = &view.state.as_ref().unwrap().project;
            assert!(!view.track_has_selected_clip(p.track(clips_track).unwrap()));
            assert!(!view.track_has_selected_clip(p.track(other_track).unwrap()));
        });
    }

    #[gpui::test]
    fn filtered_and_folded_hidden_tracks_excluded_from_multitrack_clip_and_time_selections(
        cx: &mut TestAppContext,
    ) {
        let mut model = hex_project::Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        let tag = hex_project::TrackTag::new("drums").unwrap();
        let mut add_midi_track = |name: &str| {
            let hex_project::Created::Track(id) = model
                .execute(hex_project::Command::from(
                    hex_project::MidiCommand::AddMidiTrack { name: name.into() },
                ))
                .unwrap()
            else {
                panic!("track")
            };
            let hex_project::Created::Clip(clip) = model
                .execute(hex_project::Command::from(
                    hex_project::MidiCommand::PlaceMidiClip {
                        track: id,
                        start: hex_project::BeatTime::ZERO,
                        length: hex_project::BeatTime::from_quarters(2).unwrap(),
                    },
                ))
                .unwrap()
            else {
                panic!("clip")
            };
            (id, clip)
        };
        let (t0, clip0) = add_midi_track("top");
        let (child, _clip_child) = add_midi_track("child");
        let (t2, clip2) = add_midi_track("bottom");
        let hex_project::Created::Track(group) = model
            .execute(hex_project::Command::from(
                hex_project::TrackCommand::GroupTracks {
                    tracks: hex_project::TrackSelectionIds::new(&[child]).unwrap(),
                    name: "grp".into(),
                },
            ))
            .unwrap()
        else {
            panic!("group")
        };
        for track in [t0, t2] {
            model
                .execute(hex_project::Command::from(
                    hex_project::TrackCommand::SetTrackTags {
                        track,
                        tags: vec![tag.clone()],
                    },
                ))
                .unwrap();
        }
        let project = model.project().clone();
        let (_, preview) = hex_engine::compile::project_with_midi_preview(
            &project,
            &std::collections::BTreeMap::new(),
        )
        .expect("midi preview");
        let (handle, editor) =
            super::super::clip_drag_ui_test::editor_window(cx, project, Arc::new(preview));
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(gpui::size(gpui::px(1200.0), gpui::px(720.0)));
        editor.update(&mut visual, |view, cx| {
            view.mode = crate::editor::EditorMode::Arrangement;
            cx.notify();
        });
        visual.run_until_parked();

        // 1. Fold group -> hides `child` between `t0` and `t2`.
        editor.update(&mut visual, |view, cx| {
            view.timeline_nav
                .arrangement_focus
                .projection
                .toggle_fold(group);
            cx.notify();
        });
        visual.run_until_parked();

        click(&mut visual, clip0, Modifiers::default());
        click(
            &mut visual,
            clip2,
            Modifiers {
                shift: true,
                ..Modifiers::default()
            },
        );
        assert_eq!(
            editor.read_with(&visual, |view, _| {
                view.selected_clip_ids()
                    .into_iter()
                    .collect::<BTreeSet<_>>()
            }),
            BTreeSet::from([clip0, clip2]),
            "Shift-click across a folded group must not select hidden child clips"
        );
        editor.update(&mut visual, |view, _| {
            view.interaction.time_selection = Some(super::super::time_selection::TimeSelection {
                anchor_track: Some(t0),
                end_track: Some(t2),
                anchor_frame: 0,
                end_frame: 48_000,
            });
            view.interaction.time_selection_project_scope = false;
            let range = view.normalized_time_selection().expect("filtered range");
            assert_eq!(
                range.tracks(),
                &[t0, group, t2],
                "time selection across folded group must exclude hidden child track"
            );
        });

        // 2. Unfold group and apply tag filter -> hides both `group` and `child`.
        editor.update(&mut visual, |view, cx| {
            view.timeline_nav
                .arrangement_focus
                .projection
                .toggle_fold(group);
            view.timeline_nav
                .arrangement_focus
                .projection
                .set_tag_filter(Some(tag.clone()));
            cx.notify();
        });
        visual.run_until_parked();

        click(&mut visual, clip0, Modifiers::default());
        click(
            &mut visual,
            clip2,
            Modifiers {
                shift: true,
                ..Modifiers::default()
            },
        );
        assert_eq!(
            editor.read_with(&visual, |view, _| {
                view.selected_clip_ids()
                    .into_iter()
                    .collect::<BTreeSet<_>>()
            }),
            BTreeSet::from([clip0, clip2]),
            "Shift-click under a tag filter must not select hidden tracks' clips"
        );
        editor.update(&mut visual, |view, _| {
            view.interaction.time_selection = Some(super::super::time_selection::TimeSelection {
                anchor_track: Some(t0),
                end_track: Some(t2),
                anchor_frame: 0,
                end_frame: 48_000,
            });
            let range = view
                .normalized_time_selection()
                .expect("tag-filtered range");
            assert_eq!(
                range.tracks(),
                &[t0, t2],
                "time selection under tag filter must exclude hidden intermediate tracks"
            );
        });
    }
}
