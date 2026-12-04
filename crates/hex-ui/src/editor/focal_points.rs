//! Visual Arrangement track focal points (`8` toggle, hold-`8` hover/click
//! deletion, lane overlays, and live playhead/play-mark track-header spotlighting).
use super::{EditorMode, EditorView, ViewState, viewport::Viewport};
use crate::theme;
use gpui::{
    AnyElement, Context, Hsla, KeyDownEvent, KeyUpEvent, Window, div, prelude::*, px, relative, rgb,
};
use hex_project::{BeatTime, Command, FocalMarkTarget, FocalRange, Track, TrackId};
use hex_session::service::Request;
use std::collections::BTreeSet;
use std::sync::atomic::Ordering;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum FocalDeleteKey {
    #[default]
    Up,
    Held,
    Used,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct FocalRangeTarget {
    pub(super) track: TrackId,
    pub(super) range: FocalRange,
}

struct SubmittedFocalDeletes {
    generation: u64,
    revision: u64,
    targets: BTreeSet<(TrackId, u64, u64)>,
}

#[derive(Default)]
pub(super) struct FocalDeleteState {
    key: FocalDeleteKey,
    hovered: Option<FocalRangeTarget>,
    consumed_mouse_down: bool,
    /// Prevent double-toggling the same focal range on rapid clicks before the
    /// worker publishes the next revision.
    submitted: Option<SubmittedFocalDeletes>,
}

impl FocalDeleteState {
    pub(super) fn is_active(&self) -> bool {
        self.key != FocalDeleteKey::Up
    }
}

pub(super) fn focal_color() -> u32 {
    theme::color(theme::PaletteRole::Secondary)
}

pub(super) fn focal_hover_color(accent: u32) -> u32 {
    let blend = |shift: u32| {
        let channel = ((accent >> shift) & 0xff) as f32;
        (channel + (255.0 - channel) * 0.45)
            .round()
            .clamp(0.0, 255.0) as u32
    };
    (blend(16) << 16) | (blend(8) << 8) | blend(0)
}

/// Build the visual track-header highlight overlay for a currently focused track.
/// Used identically by both the 60 Hz sibling `FocalHeadersView` and inline fallback.
pub(super) fn build_header_focal_overlay(track_id: TrackId, accent: u32) -> gpui::Div {
    div()
        .debug_selector(move || format!("focal-track-header-{}", track_id.value()))
        .size_full()
        .relative()
        .overflow_hidden()
        .bg(Hsla::from(rgb(accent)).alpha(0.20))
        // Crisp 3px left glowing rail.
        .child(
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .left_0()
                .w(px(3.0))
                .bg(rgb(accent)),
        )
        // Top & bottom accent rules so focused headers pop in tall mixes.
        .child(
            div()
                .absolute()
                .top_0()
                .left_0()
                .right_0()
                .h(px(1.5))
                .bg(Hsla::from(rgb(accent)).alpha(0.85)),
        )
        .child(
            div()
                .absolute()
                .bottom_0()
                .left_0()
                .right_0()
                .h(px(1.5))
                .bg(Hsla::from(rgb(accent)).alpha(0.85)),
        )
}

impl EditorView {
    /// Reference timeline frame used to highlight focused track headers:
    /// the live playhead while playing, or the active play mark / cursor while stopped.
    pub(super) fn focal_reference_frame(&self) -> Option<u64> {
        self.state.as_ref()?;
        let playing = self
            .audio_status()
            .is_some_and(|status| status.playing.load(Ordering::Acquire));
        if playing {
            return Some(self.audible_cursor_position());
        }
        let has_play_mark = self.interaction.play_start_at_beginning
            || self.valid_locked_play_start().is_some()
            || self.normalized_time_selection().is_some()
            || self
                .interaction
                .edit_cursor
                .is_some_and(|cursor| cursor.generation == self.project_generation);
        if has_play_mark {
            Some(self.playback_start_frame())
        } else {
            Some(self.audible_cursor_position())
        }
    }

    /// Set of tracks currently marked as focal at [`Self::focal_reference_frame`].
    pub(super) fn active_focal_tracks(&self) -> BTreeSet<TrackId> {
        let Some(state) = self.state.as_ref() else {
            return BTreeSet::new();
        };
        let Some(frame) = self.focal_reference_frame() else {
            return BTreeSet::new();
        };
        let Ok(beat) = state.project.tempo_map().frame_to_beat(frame) else {
            return BTreeSet::new();
        };
        state
            .project
            .tracks()
            .iter()
            .filter(|track| track.is_focal_at(beat))
            .map(Track::id)
            .collect()
    }

    pub(super) fn is_track_currently_focal(&self, track_id: TrackId) -> bool {
        let Some(state) = self.state.as_ref() else {
            return false;
        };
        let Some(track) = state.project.track(track_id) else {
            return false;
        };
        if track.focal_ranges().is_empty() {
            return false;
        }
        let Some(frame) = self.focal_reference_frame() else {
            return false;
        };
        let Ok(beat) = state.project.tempo_map().frame_to_beat(frame) else {
            return false;
        };
        track.is_focal_at(beat)
    }

    /// Resolve the target `(tracks, start, end)` for pressing `8` in Arrangement view.
    fn focal_toggle_target(&self) -> Option<(Vec<TrackId>, BeatTime, BeatTime)> {
        let state = self.state.as_ref()?;
        let tempo = state.project.tempo_map();

        // 1. Explicit Arrangement time selection (covers clips and/or empty lane time).
        if let Some(range) = self.normalized_time_selection()
            && !range.tracks().is_empty()
            && let Ok(start) = tempo.frame_to_beat(range.start())
            && let Ok(end) = tempo.frame_to_beat(range.end())
            && start < end
        {
            return Some((range.tracks().to_vec(), start, end));
        }

        // 2. Selected Arrangement clip(s): union their tracks and bounding beat span.
        let selected_clips = self.selected_clip_ids();
        if !selected_clips.is_empty() {
            let mut tracks = Vec::new();
            let mut min_start: Option<BeatTime> = None;
            let mut max_end: Option<BeatTime> = None;
            for track in state.project.tracks() {
                let mut track_hit = false;
                for clip in track.clips() {
                    if selected_clips.contains(&clip.id())
                        && let Some(end_frame) = clip.start().checked_add(clip.duration())
                        && let Ok(start) = tempo.frame_to_beat(clip.start())
                        && let Ok(end) = tempo.frame_to_beat(end_frame)
                        && start < end
                    {
                        track_hit = true;
                        min_start = Some(min_start.map_or(start, |old| old.min(start)));
                        max_end = Some(max_end.map_or(end, |old| old.max(end)));
                    }
                }
                for clip in track.midi_clips() {
                    if selected_clips.contains(&clip.id())
                        && let Some(end_raw) = clip.start().raw().checked_add(clip.length().raw())
                    {
                        let start = clip.start();
                        let end = BeatTime::from_raw(end_raw);
                        if start < end {
                            track_hit = true;
                            min_start = Some(min_start.map_or(start, |old| old.min(start)));
                            max_end = Some(max_end.map_or(end, |old| old.max(end)));
                        }
                    }
                }
                if track_hit {
                    tracks.push(track.id());
                }
            }
            if let (Some(start), Some(end)) = (min_start, max_end)
                && !tracks.is_empty()
                && start < end
            {
                return Some((tracks, start, end));
            }
        }

        // 3. Single selected Arrangement section + selected track(s).
        if self.sections.selected_ids().len() <= 1
            && let Some(section_id) = self.sections.selected
            && let Some(section) = state.project.arrangement_section(section_id)
        {
            let mut tracks: Vec<TrackId> = state
                .project
                .tracks()
                .iter()
                .filter(|track| self.track_selection.contains(track.id()))
                .map(Track::id)
                .collect();
            if tracks.is_empty()
                && let Some(selected) = self.selected_track()
                && state.project.track(selected).is_some()
            {
                tracks.push(selected);
            }
            if !tracks.is_empty() {
                return Some((tracks, section.start(), section.end()));
            }
        }

        None
    }

    /// Toggle focal-point marking on the current Arrangement selection (`8`).
    pub(super) fn toggle_focal_point(&mut self, window: &Window) -> bool {
        if self.mode != EditorMode::Arrangement
            || self.has_blocking_overlay()
            || self.midi_editor.focus.is_focused(window)
            || self.audio_detail.focus.is_focused(window)
        {
            return false;
        }
        let Some((tracks, start, end)) = self.focal_toggle_target() else {
            self.status = "select a time range or clip, then press 8 to toggle focal point".into();
            return false;
        };
        let mark_type = self
            .state
            .as_ref()
            .and_then(|state| state.project.mark_types().first())
            .map_or(FocalMarkTarget::Starter(0), |mt| {
                FocalMarkTarget::Existing(mt.id())
            });
        self.enqueue(Request::Edit(Command::ToggleTrackFocalRange {
            tracks,
            start,
            end,
            mark_type,
        }))
    }

    pub(super) fn has_any_focal_ranges(&self) -> bool {
        self.state.as_ref().is_some_and(|state| {
            state
                .project
                .tracks()
                .iter()
                .any(|track| !track.focal_ranges().is_empty())
        })
    }

    pub(super) fn is_focal_delete_mode(&self) -> bool {
        self.focal_delete.key != FocalDeleteKey::Up
            && self.mode == EditorMode::Arrangement
            && !self.has_blocking_overlay()
    }

    fn focal_key_context_valid(&self, window: &Window, cx: &Context<Self>) -> bool {
        if self.mode != EditorMode::Arrangement
            || self.has_blocking_overlay()
            || self.midi_editor.focus.is_focused(window)
            || self.audio_detail.focus.is_focused(window)
            || self.gain_numeric_editing(cx)
            || self.interaction.active_clip_drag.is_some()
            || self.interaction.active_trim_drag.is_some()
            || self.interaction.time_selection_gesture.is_some()
            || self.interaction.clip_paint_gesture.is_some()
            || self.sections.held()
        {
            return false;
        }
        let context = window.context_stack();
        context.iter().any(|key| key.contains("hex_editor"))
            && !context.iter().any(|key| {
                key.contains("hex_text_editing")
                    || key.contains("hex_text_input")
                    || key.contains("hex_browser_search")
                    || key.contains("hex_midi")
                    || key.contains("hex_audio_events")
                    || key.contains("hex_device_selection")
            })
    }

    /// Delay the `8` toggle until release when focal marks exist so holding `8`
    /// enters hover-and-click deletion mode without toggling the selection.
    pub(super) fn focal_delete_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &Window,
        cx: &Context<Self>,
    ) -> bool {
        if event.keystroke.key == "escape" && self.focal_delete.key != FocalDeleteKey::Up {
            self.cancel_focal_delete();
            return true;
        }
        if event.keystroke.key != "8" || event.keystroke.modifiers != gpui::Modifiers::default() {
            return false;
        }
        if self.focal_delete.key != FocalDeleteKey::Up {
            if event.is_held && self.focal_delete.key == FocalDeleteKey::Held {
                // Holding `8` past OS key-repeat counts as an intentional hold
                // so releasing without clicking will not toggle the selection.
                self.focal_delete.key = FocalDeleteKey::Used;
            }
            return true;
        }
        if event.is_held
            || !self.focal_key_context_valid(window, cx)
            || !self.has_any_focal_ranges()
        {
            return false;
        }
        self.focal_delete.key = FocalDeleteKey::Held;
        let mouse = window.mouse_position();
        self.focal_delete.hovered =
            self.hit_test_focal_range(f32::from(mouse.x), f32::from(mouse.y));
        true
    }

    pub(super) fn focal_delete_key_up(&mut self, event: &KeyUpEvent, window: &Window) -> bool {
        if event.keystroke.key != "8" {
            return false;
        }
        let prior = std::mem::take(&mut self.focal_delete.key);
        self.focal_delete.hovered = None;
        self.focal_delete.submitted = None;
        if prior == FocalDeleteKey::Held && self.mode == EditorMode::Arrangement {
            self.toggle_focal_point(window);
        }
        matches!(prior, FocalDeleteKey::Held | FocalDeleteKey::Used)
    }

    pub(super) fn cancel_focal_delete(&mut self) -> bool {
        let changed = self.focal_delete.key != FocalDeleteKey::Up
            || self.focal_delete.hovered.is_some()
            || self.focal_delete.consumed_mouse_down
            || self.focal_delete.submitted.is_some();
        self.focal_delete = FocalDeleteState::default();
        changed
    }

    pub(super) fn clear_focal_delete_submitted(&mut self) {
        self.focal_delete.submitted = None;
    }

    fn focal_range_already_submitted(
        &self,
        revision: u64,
        track: TrackId,
        range: FocalRange,
    ) -> bool {
        self.focal_delete.submitted.as_ref().is_some_and(|batch| {
            batch.generation == self.project_generation
                && batch.revision == revision
                && batch
                    .targets
                    .contains(&(track, range.start().raw(), range.end().raw()))
        })
    }

    /// Hit-test visible Arrangement focal ranges at window pointer `(x, y)`
    /// using the exact lane and viewport geometry rendered by [`Self::focal_lane_overlays`].
    pub(super) fn hit_test_focal_range(&self, x: f32, y: f32) -> Option<FocalRangeTarget> {
        if self.mode != EditorMode::Arrangement
            || self.has_blocking_overlay()
            || self.context_menu.is_some()
            || self.settings.theme.open
            || self.settings.tuning.open
            || super::device_panel::picker_is_open(self)
        {
            return None;
        }
        let state = self.state.as_ref()?;
        let viewport = self.visible_viewport(state.timeline_frames);
        let viewport_end = viewport.start.checked_add(viewport.length)?;
        if viewport.length == 0 {
            return None;
        }
        let (track_id, lane) = self.visible_lane_at(x, y)?;
        if lane.width <= 0.0 || lane.height <= 0.0 {
            return None;
        }
        let track = state.project.track(track_id)?;
        let tempo = state.project.tempo_map();
        for &range in track.focal_ranges() {
            if self.focal_range_already_submitted(state.revision, track_id, range) {
                continue;
            }
            let Ok(start_frame) = tempo.beat_to_frame(range.start()) else {
                continue;
            };
            let Ok(end_frame) = tempo.beat_to_frame(range.end()) else {
                continue;
            };
            let visible_start = start_frame.max(viewport.start);
            let visible_end = end_frame.min(viewport_end);
            if visible_start >= visible_end {
                continue;
            }
            let left_frac = (visible_start - viewport.start) as f32 / viewport.length as f32;
            let width_frac = (visible_end - visible_start) as f32 / viewport.length as f32;
            let left_px = lane.left + left_frac * lane.width;
            let right_px = (left_px + width_frac * lane.width).max(left_px + 2.0);
            if x >= left_px && x <= right_px {
                return Some(FocalRangeTarget {
                    track: track_id,
                    range,
                });
            }
        }
        None
    }

    pub(super) fn update_focal_delete_hover(&mut self, x: f32, y: f32) -> bool {
        let next = if self.is_focal_delete_mode() {
            self.hit_test_focal_range(x, y)
        } else {
            None
        };
        if self.focal_delete.hovered != next {
            self.focal_delete.hovered = next;
            true
        } else {
            false
        }
    }

    pub(super) fn delete_focal_range_at(&mut self, x: f32, y: f32) -> bool {
        if !self.is_focal_delete_mode() {
            return false;
        }
        let Some(target) = self.hit_test_focal_range(x, y) else {
            return false;
        };
        let Some(revision) = self.state.as_ref().map(|state| state.revision) else {
            return false;
        };
        self.focal_delete.key = FocalDeleteKey::Used;
        self.focal_delete.consumed_mouse_down = true;
        self.interaction.suppress_cursor_click = true;
        let key = (
            target.track,
            target.range.start().raw(),
            target.range.end().raw(),
        );
        let already_submitted =
            self.focal_range_already_submitted(revision, target.track, target.range);
        if !already_submitted
            && self.enqueue(Request::Edit(Command::RemoveTrackFocalRange {
                track: target.track,
                start: target.range.start(),
                end: target.range.end(),
            }))
        {
            match &mut self.focal_delete.submitted {
                Some(batch)
                    if batch.generation == self.project_generation
                        && batch.revision == revision =>
                {
                    batch.targets.insert(key);
                }
                slot => {
                    let mut targets = BTreeSet::new();
                    targets.insert(key);
                    *slot = Some(SubmittedFocalDeletes {
                        generation: self.project_generation,
                        revision,
                        targets,
                    });
                }
            }
        }
        self.focal_delete.hovered = None;
        true
    }

    pub(super) fn finish_focal_delete_mouse_up(&mut self) -> bool {
        std::mem::take(&mut self.focal_delete.consumed_mouse_down)
    }

    /// Lane overlays highlighting every visible focal range on `track`, covering
    /// both clips and empty lane time. Lights up on hover while holding `8`.
    pub(super) fn focal_lane_overlays(
        &self,
        state: &ViewState,
        track: &Track,
        viewport: Viewport,
        scale_factor: f32,
    ) -> Vec<AnyElement> {
        let ranges = track.focal_ranges();
        if ranges.is_empty() || viewport.length == 0 {
            return Vec::new();
        }
        let Some(viewport_end) = viewport.start.checked_add(viewport.length) else {
            return Vec::new();
        };
        let tempo = state.project.tempo_map();
        let accent = focal_color();
        let delete_mode = self.is_focal_delete_mode();
        let hovered_range = if delete_mode {
            self.focal_delete
                .hovered
                .filter(|target| target.track == track.id())
                .map(|target| target.range)
        } else {
            None
        };
        let hover_accent = focal_hover_color(accent);
        let track_id = track.id();
        let hairline = 1.0 / scale_factor.max(1.0);

        let mut overlays = Vec::new();
        for (index, &range) in ranges.iter().enumerate() {
            let Ok(start_frame) = tempo.beat_to_frame(range.start()) else {
                continue;
            };
            let Ok(end_frame) = tempo.beat_to_frame(range.end()) else {
                continue;
            };
            let visible_start = start_frame.max(viewport.start);
            let visible_end = end_frame.min(viewport_end);
            if visible_start >= visible_end {
                continue;
            }
            let left_frac = (visible_start - viewport.start) as f32 / viewport.length as f32;
            let width_frac = (visible_end - visible_start) as f32 / viewport.length as f32;
            let show_left_edge = start_frame >= viewport.start;
            let show_right_edge = end_frame <= viewport_end;
            let is_hovered = hovered_range == Some(range);
            let line_color = if is_hovered { hover_accent } else { accent };
            let wash_alpha = if is_hovered { 0.38 } else { 0.18 };
            let top_bar_height = if is_hovered { 3.5 } else { 2.5 };
            let bottom_rule_height = if is_hovered { 2.5 } else { 1.5 };
            let bottom_rule_alpha = if is_hovered { 1.0 } else { 0.65 };
            let edge_width = if is_hovered { 2.0 } else { hairline };
            let edge_alpha = if is_hovered { 0.95 } else { 0.60 };

            let overlay = div()
                .debug_selector(move || format!("focal-range-{}-{index}", track_id.value()))
                .absolute()
                .top_0()
                .bottom_0()
                .left(relative(left_frac))
                .w(relative(width_frac))
                .overflow_hidden()
                .when(delete_mode, |el| el.cursor_pointer())
                // Translucent theme secondary wash over clips and empty lane time.
                .bg(Hsla::from(rgb(line_color)).alpha(wash_alpha))
                // Bold luminous top accent bar.
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .right_0()
                        .h(px(top_bar_height))
                        .bg(rgb(line_color)),
                )
                // Bottom anchor rule.
                .child(
                    div()
                        .absolute()
                        .bottom_0()
                        .left_0()
                        .right_0()
                        .h(px(bottom_rule_height))
                        .bg(Hsla::from(rgb(line_color)).alpha(bottom_rule_alpha)),
                )
                .when(show_left_edge, |el| {
                    el.child(
                        div()
                            .absolute()
                            .top_0()
                            .bottom_0()
                            .left_0()
                            .w(px(edge_width))
                            .bg(Hsla::from(rgb(line_color)).alpha(edge_alpha)),
                    )
                })
                .when(show_right_edge, |el| {
                    el.child(
                        div()
                            .absolute()
                            .top_0()
                            .bottom_0()
                            .right_0()
                            .w(px(edge_width))
                            .bg(Hsla::from(rgb(line_color)).alpha(edge_alpha)),
                    )
                })
                .when(is_hovered, |el| {
                    el.child(
                        div()
                            .debug_selector(move || {
                                format!("focal-range-hover-{}-{index}", track_id.value())
                            })
                            .absolute()
                            .inset_0()
                            .border_1()
                            .border_color(Hsla::from(rgb(hover_accent)).alpha(0.95)),
                    )
                });
            overlays.push(overlay.into_any_element());
        }
        overlays
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
mod tests {
    use super::*;
    use crate::editor::ViewState;
    use crate::editor::edit_cursor::EditCursor;
    use crate::editor::playback_subviews::EditorWindowRoot;
    use crate::editor::time_selection::TimeSelection;
    use crate::editor::viewport::Viewport;
    use gpui::{
        AnyWindowHandle, AppContext, Empty, Entity, TestAppContext, VisualTestContext, size,
    };
    use hex_project::{Command, Created, Editor, Project};
    use hex_session::service::Service;
    use std::sync::Arc;
    use std::time::Instant;

    const TIMELINE_FRAMES: u64 = 384_000;

    fn view_state(project: Project, revision: u64) -> Arc<ViewState> {
        Arc::new(ViewState {
            canonical_audio_source: None,
            comparison_audio: None,
            project: Arc::new(project),
            waveforms: Default::default(),
            source_overviews: Default::default(),
            audio_clip_waveforms: Default::default(),
            midi_preview: Default::default(),
            gain_preview: Ok(Arc::new(hex_engine::GainAutomationPreview::default())),
            timeline_frames: TIMELINE_FRAMES,
            can_undo: false,
            can_redo: false,
            revision,
            unsaved: false,
            document_path: None,
        })
    }

    fn mount_hosted_window(
        cx: &mut TestAppContext,
        project: Project,
    ) -> (AnyWindowHandle, Entity<EditorView>) {
        cx.update(crate::editor::bind_editor_keys);
        let bootstrap = cx.add_window(|_, _| Empty);
        let handle: AnyWindowHandle = *bootstrap;
        let editor = cx
            .update_window(handle, |_, window, cx| {
                let service = Service::new(48_000, 32, 8_000_000).expect("test service");
                let root = window.replace_root(cx, |window, cx| {
                    let editor = cx.new(|cx| {
                        let mut view = EditorView::new(
                            window,
                            cx,
                            service,
                            Err("focal points ui test".into()),
                        );
                        while view.service.try_event().is_ok() {}
                        view.viewport = Some(Viewport::fit(TIMELINE_FRAMES));
                        view.state = Some(view_state(project, 1));
                        view
                    });
                    EditorWindowRoot::new(editor, cx)
                });
                root.read(cx).editor()
            })
            .expect("hosted root window");
        let deadline = crate::test_wait::hang_deadline();
        while editor.read_with(cx, |view, _| view.settings.playback.loading) {
            cx.run_until_parked();
            assert!(Instant::now() < deadline, "playback settings did not load");
        }
        (handle, editor)
    }

    #[gpui::test]
    fn key_8_toggles_focal_overlay_and_live_header_highlight_updates_without_rebuilding_editor(
        cx: &mut TestAppContext,
    ) {
        let mut model = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        let Created::Track(synth) = model
            .execute(Command::AddTrack {
                name: "synth".into(),
            })
            .unwrap()
        else {
            panic!("synth track");
        };
        let Created::Track(drums) = model
            .execute(Command::AddTrack {
                name: "drums".into(),
            })
            .unwrap()
        else {
            panic!("drums track");
        };
        // Leave synth empty and place a clip on drums to verify overlays cover empty time too.
        model
            .execute(Command::PlaceMidiClip {
                track: drums,
                start: BeatTime::from_quarters(4).unwrap(),
                length: BeatTime::from_quarters(4).unwrap(),
            })
            .unwrap();

        let tempo = model.project().tempo_map().clone();
        let beat2 = tempo
            .beat_to_frame(BeatTime::from_quarters(2).unwrap())
            .unwrap();
        let beat4 = tempo
            .beat_to_frame(BeatTime::from_quarters(4).unwrap())
            .unwrap();
        let beat5 = tempo
            .beat_to_frame(BeatTime::from_quarters(5).unwrap())
            .unwrap();
        let beat8 = tempo
            .beat_to_frame(BeatTime::from_quarters(8).unwrap())
            .unwrap();
        let beat10 = tempo
            .beat_to_frame(BeatTime::from_quarters(10).unwrap())
            .unwrap();

        let (handle, editor) = mount_hosted_window(cx, model.project().clone());
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1200.0), px(720.0)));
        visual.run_until_parked();

        // Select empty time [beat 4, beat 8) on synth and press `8`.
        visual.update(|window, cx| {
            editor.update(cx, |view, cx| {
                view.focus.focus(window);
                view.selected_track = Some(synth);
                view.interaction.time_selection = Some(TimeSelection {
                    anchor_track: Some(synth),
                    end_track: Some(synth),
                    anchor_frame: beat4,
                    end_frame: beat8,
                });
                cx.notify();
            });
        });
        visual.run_until_parked();
        visual.simulate_keystrokes("8");
        visual.run_until_parked();

        // Verify `ToggleTrackFocalRange` was dispatched for synth [4, 8).
        let enqueued = editor.read_with(&visual, |view, _| {
            view.test_probes.last_enqueued_edit.clone()
        });
        let Some(command @ Command::ToggleTrackFocalRange { .. }) = enqueued else {
            panic!("expected ToggleTrackFocalRange after pressing 8, got {enqueued:?}");
        };
        model.execute(command).unwrap();
        assert_eq!(
            model.project().track(synth).unwrap().focal_ranges().len(),
            1
        );

        // Install updated project with play mark at beat 4 -> lane overlay + synth header highlight appear.
        let updated = view_state(model.project().clone(), 2);
        editor.update(&mut visual, |view, cx| {
            view.state = Some(updated);
            view.interaction.time_selection = None;
            view.interaction.edit_cursor = Some(EditCursor {
                track: Some(synth),
                frame: beat4,
                generation: view.project_generation,
                pulse_color: theme::color(theme::PaletteRole::Text),
                pulse_started: Instant::now(),
            });
            cx.notify();
        });
        visual.run_until_parked();

        let synth_range_sel: &'static str =
            Box::leak(format!("focal-range-{}-0", synth.value()).into_boxed_str());
        let synth_range_star_sel: &'static str =
            Box::leak(format!("focal-range-star-{}-0", synth.value()).into_boxed_str());
        let synth_header_sel: &'static str =
            Box::leak(format!("focal-track-header-{}", synth.value()).into_boxed_str());
        let synth_header_star_sel: &'static str =
            Box::leak(format!("focal-track-star-{}", synth.value()).into_boxed_str());
        let drums_header_sel: &'static str =
            Box::leak(format!("focal-track-header-{}", drums.value()).into_boxed_str());

        assert!(
            visual.debug_bounds(synth_range_sel).is_some(),
            "expected focal lane overlay over empty time"
        );
        assert!(
            visual.debug_bounds(synth_range_star_sel).is_none(),
            "focal lane overlay must not render a star icon badge"
        );
        assert!(
            visual.debug_bounds(synth_header_sel).is_some(),
            "expected synth track header to highlight at play mark beat 4"
        );
        assert!(
            visual.debug_bounds(synth_header_star_sel).is_none(),
            "focal track header overlay must not render a star icon badge"
        );
        assert!(
            visual.debug_bounds(drums_header_sel).is_none(),
            "drums track should not highlight"
        );

        // Clear stopped edit cursor so offline playhead drives real-time header updates.
        editor.update(&mut visual, |view, cx| {
            view.interaction.edit_cursor = None;
            view.audio_pub.offline_cursor = beat2;
            cx.notify();
        });
        visual.run_until_parked();
        assert!(
            visual.debug_bounds(synth_header_sel).is_none(),
            "expected highlight cleared at beat 2"
        );

        let editor_renders_before = editor.read_with(&visual, |view, _| view.render_count);
        let focal_renders_before = editor.read_with(&visual, |view, cx| {
            view.playback_subviews
                .subview_render_counts(cx)
                .focal_headers
        });

        // Move playhead into [beat 4, beat 8) via 60 Hz sync path -> ZERO EditorView rebuilds!
        editor.update(&mut visual, |view, cx| {
            view.audio_pub.offline_cursor = beat5;
            assert!(view.sync_playhead_and_position_subviews(cx, true));
        });
        visual.run_until_parked();
        assert!(
            visual.debug_bounds(synth_header_sel).is_some(),
            "expected sibling FocalHeadersView to highlight synth header at beat 5"
        );
        assert_eq!(
            editor.read_with(&visual, |view, _| view.render_count),
            editor_renders_before,
            "entering a focal range on playback ticks must not rebuild EditorView"
        );
        assert!(
            editor.read_with(&visual, |view, cx| {
                view.playback_subviews
                    .subview_render_counts(cx)
                    .focal_headers
            }) > focal_renders_before
        );

        // Move playhead past beat 8 -> highlight turns off with ZERO EditorView rebuilds!
        editor.update(&mut visual, |view, cx| {
            view.audio_pub.offline_cursor = beat10;
            assert!(view.sync_playhead_and_position_subviews(cx, true));
        });
        visual.run_until_parked();
        assert!(
            visual.debug_bounds(synth_header_sel).is_none(),
            "expected sibling FocalHeadersView to clear highlight after beat 8"
        );
        assert_eq!(
            editor.read_with(&visual, |view, _| view.render_count),
            editor_renders_before
        );
    }

    #[gpui::test]
    fn hold_8_lights_up_hovered_focal_mark_and_deletes_on_click(cx: &mut TestAppContext) {
        let mut model = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        let Created::Track(synth) = model
            .execute(Command::AddTrack {
                name: "synth".into(),
            })
            .unwrap()
        else {
            panic!("synth track");
        };
        let Created::Track(drums) = model
            .execute(Command::AddTrack {
                name: "drums".into(),
            })
            .unwrap()
        else {
            panic!("drums track");
        };
        let q4 = BeatTime::from_quarters(4).unwrap();
        let q8 = BeatTime::from_quarters(8).unwrap();
        let q12 = BeatTime::from_quarters(12).unwrap();
        let q16 = BeatTime::from_quarters(16).unwrap();
        model
            .execute(Command::ToggleTrackFocalRange {
                tracks: vec![synth],
                start: q4,
                end: q8,
                mark_type: FocalMarkTarget::Starter(0),
            })
            .unwrap();
        let default_mark = model.project().mark_types()[0].id();
        model
            .execute(Command::ToggleTrackFocalRange {
                tracks: vec![synth],
                start: q12,
                end: q16,
                mark_type: FocalMarkTarget::Existing(default_mark),
            })
            .unwrap();

        let tempo = model.project().tempo_map().clone();
        let beat4 = tempo.beat_to_frame(q4).unwrap();
        let beat8 = tempo.beat_to_frame(q8).unwrap();

        let (handle, editor) = mount_hosted_window(cx, model.project().clone());
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1200.0), px(720.0)));
        visual.run_until_parked();

        // Keep an active time selection on drums so we prove hold-8 delete does
        // not accidentally toggle drums on key release, while a quick tap still does.
        // Also leave `viewport == None` (the default fit-zoom state on real opens).
        visual.update(|window, cx| {
            editor.update(cx, |view, cx| {
                view.viewport = None;
                view.focus.focus(window);
                view.selected_track = Some(drums);
                view.interaction.time_selection = Some(TimeSelection {
                    anchor_track: Some(drums),
                    end_track: Some(drums),
                    anchor_frame: beat4,
                    end_frame: beat8,
                });
                cx.notify();
            });
        });
        visual.run_until_parked();

        let range0_sel: &'static str =
            Box::leak(format!("focal-range-{}-0", synth.value()).into_boxed_str());
        let range1_sel: &'static str =
            Box::leak(format!("focal-range-{}-1", synth.value()).into_boxed_str());
        let hover0_sel: &'static str =
            Box::leak(format!("focal-range-hover-{}-0", synth.value()).into_boxed_str());
        let hover1_sel: &'static str =
            Box::leak(format!("focal-range-hover-{}-1", synth.value()).into_boxed_str());

        let bounds0 = visual
            .debug_bounds(range0_sel)
            .expect("first focal range bounds");
        let bounds1 = visual
            .debug_bounds(range1_sel)
            .expect("second focal range bounds");
        let center0 = bounds0.center();
        let center1 = bounds1.center();

        // Hovering before holding `8` must not light up any focal mark.
        visual.simulate_mouse_move(center0, None, gpui::Modifiers::default());
        visual.run_until_parked();
        assert!(visual.debug_bounds(hover0_sel).is_none());
        assert!(visual.debug_bounds(hover1_sel).is_none());

        // Press and hold `8`: the mark already under the cursor lights up immediately.
        let key8 = gpui::Keystroke::parse("8").unwrap();
        visual.simulate_event(gpui::KeyDownEvent {
            keystroke: key8.clone(),
            is_held: false,
        });
        visual.run_until_parked();
        assert!(
            visual.debug_bounds(hover0_sel).is_some(),
            "hovered focal mark should light up immediately when holding 8"
        );
        assert!(visual.debug_bounds(hover1_sel).is_none());

        // Moving to the second focal mark lights up the second mark only.
        visual.simulate_mouse_move(center1, None, gpui::Modifiers::default());
        visual.run_until_parked();
        assert!(visual.debug_bounds(hover0_sel).is_none());
        assert!(
            visual.debug_bounds(hover1_sel).is_some(),
            "second focal mark should light up on hover while holding 8"
        );

        // Moving back to the first focal mark and clicking deletes it.
        visual.simulate_mouse_move(center0, None, gpui::Modifiers::default());
        visual.run_until_parked();
        assert!(visual.debug_bounds(hover0_sel).is_some());

        visual.simulate_click(center0, gpui::Modifiers::default());
        visual.run_until_parked();

        let enqueued = editor.read_with(&visual, |view, _| {
            view.test_probes.last_enqueued_edit.clone()
        });
        assert!(
            matches!(
                enqueued,
                Some(Command::RemoveTrackFocalRange {
                    track,
                    start,
                    end,
                }) if track == synth && start == q4 && end == q8
            ),
            "clicking hovered focal mark while holding 8 must enqueue its removal, got {enqueued:?}"
        );
        assert!(
            editor.read_with(&visual, |view, _| view.interaction.edit_cursor.is_none()),
            "clicking to delete a focal mark must not place the edit cursor"
        );

        // Clicking the same mark again before the next revision must not double-toggle it.
        editor.update(&mut visual, |view, _| {
            view.test_probes.last_enqueued_edit = None;
        });
        visual.simulate_click(center0, gpui::Modifiers::default());
        visual.run_until_parked();
        assert!(
            editor.read_with(&visual, |view, _| {
                view.test_probes.last_enqueued_edit.is_none()
            }),
            "repeat click on already-submitted deletion must not re-toggle"
        );

        // Apply removal to the model and install the new revision.
        model
            .execute(Command::RemoveTrackFocalRange {
                track: synth,
                start: q4,
                end: q8,
            })
            .unwrap();
        assert_eq!(
            model.project().track(synth).unwrap().focal_ranges(),
            &[FocalRange::new(q12, q16, default_mark).unwrap()]
        );
        let updated = view_state(model.project().clone(), 2);
        editor.update(&mut visual, |view, cx| {
            view.state = Some(updated);
            cx.notify();
        });
        visual.run_until_parked();

        // Releasing `8` after deleting must NOT toggle drums' selection.
        visual.simulate_event(gpui::KeyUpEvent {
            keystroke: key8.clone(),
        });
        visual.run_until_parked();
        assert!(
            editor.read_with(&visual, |view, _| {
                view.test_probes.last_enqueued_edit.is_none()
            }),
            "releasing 8 after deleting a focal mark must not toggle selection"
        );
        assert!(editor.read_with(&visual, |view, _| !view.is_focal_delete_mode()));

        // Holding `8`, hovering the remaining mark, then pressing Escape cancels without toggling.
        visual.simulate_mouse_move(center1, None, gpui::Modifiers::default());
        visual.simulate_event(gpui::KeyDownEvent {
            keystroke: key8.clone(),
            is_held: false,
        });
        visual.run_until_parked();
        // Remaining mark is now index 0 on synth.
        assert!(visual.debug_bounds(hover0_sel).is_some());
        visual.simulate_event(gpui::KeyDownEvent {
            keystroke: gpui::Keystroke::parse("escape").unwrap(),
            is_held: false,
        });
        visual.run_until_parked();
        assert!(visual.debug_bounds(hover0_sel).is_none());
        visual.simulate_event(gpui::KeyUpEvent {
            keystroke: key8.clone(),
        });
        visual.run_until_parked();
        assert!(editor.read_with(&visual, |view, _| {
            view.test_probes.last_enqueued_edit.is_none()
        }));

        // Quick tap of `8` (KeyDown + KeyUp without clicking) still toggles drums' selection.
        visual.simulate_event(gpui::KeyDownEvent {
            keystroke: key8.clone(),
            is_held: false,
        });
        visual.simulate_event(gpui::KeyUpEvent { keystroke: key8 });
        visual.run_until_parked();
        let tapped = editor.read_with(&visual, |view, _| {
            view.test_probes.last_enqueued_edit.clone()
        });
        assert!(
            matches!(
                tapped,
                Some(Command::ToggleTrackFocalRange {
                    ref tracks,
                    start,
                    end,
                    ..
                }) if tracks == &[drums] && start == q4 && end == q8
            ),
            "tapping 8 without clicking a mark must still toggle the active selection, got {tapped:?}"
        );
    }
}

#[cfg(test)]
mod unit_tests {
    use super::*;
    use hex_preferences::{RgbColor, ThemePreferences};

    struct RestoreTheme(ThemePreferences);

    impl Drop for RestoreTheme {
        fn drop(&mut self) {
            theme::apply_preferences(self.0);
        }
    }

    #[test]
    fn focal_color_tracks_theme_secondary_color() {
        let _restore = RestoreTheme(theme::preferences());
        let defaults = ThemePreferences::default();
        theme::apply_preferences(defaults);
        assert_eq!(focal_color(), defaults.secondary.packed());
        assert_eq!(focal_color(), theme::color(theme::PaletteRole::Secondary));

        let custom = ThemePreferences {
            secondary: RgbColor::new(0x61, 0xdf, 0xd5),
            ..defaults
        };
        theme::apply_preferences(custom);
        assert_eq!(focal_color(), 0x61dfd5);
        assert_eq!(focal_color(), theme::color(theme::PaletteRole::Secondary));
    }

    #[test]
    fn focal_hover_color_brightens_accent_toward_white() {
        let lit = focal_hover_color(0x75baff);
        assert_eq!(lit, 0xb3d9ff);
        assert_eq!(focal_hover_color(0xffffff), 0xffffff);
        let dark_lit = focal_hover_color(0x204060);
        assert!((dark_lit >> 16) > 0x20);
        assert!(((dark_lit >> 8) & 0xff) > 0x40);
        assert!((dark_lit & 0xff) > 0x60);
    }
}
