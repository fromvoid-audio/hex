//! Visual Arrangement track focal points (`8` toggle, lane overlays, and
//! live playhead/play-mark track-header spotlighting).
use super::{EditorMode, EditorView, ViewState, viewport::Viewport};
use crate::theme;
use gpui::{AnyElement, Hsla, Window, div, prelude::*, px, relative, rgb};
use hex_project::{BeatTime, Command, ElementColor, Track, TrackId};
use hex_session::service::Request;
use std::collections::BTreeSet;
use std::sync::atomic::Ordering;

pub(super) fn focal_colors() -> (u32, u32) {
    let colors = theme::element_colors(ElementColor::Amber);
    (colors.accent, colors.accent_text)
}

/// Build the visual track-header highlight overlay for a currently focused track.
/// Used identically by both the 60 Hz sibling `FocalHeadersView` and inline fallback.
pub(super) fn build_header_focal_overlay(
    track_id: TrackId,
    width: f32,
    height: f32,
    accent: u32,
    accent_text: u32,
) -> gpui::Div {
    let meter_reserve =
        2.0 * hex_widgets::STEREO_PEAK_BAR_WIDTH + hex_widgets::STEREO_PEAK_BAR_GAP + 8.0;
    let show_badge = width >= meter_reserve + 24.0 && height >= 18.0;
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
        .when(show_badge, |overlay| {
            overlay.child(
                div()
                    .debug_selector(move || format!("focal-track-star-{}", track_id.value()))
                    .absolute()
                    .top(px(2.0))
                    .right(px(meter_reserve))
                    .w(px(13.0))
                    .h(px(13.0))
                    .rounded(px(2.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(rgb(accent))
                    .text_color(rgb(accent_text))
                    .text_size(px(9.0))
                    .line_height(px(11.0))
                    .child(theme::text("★")),
            )
        })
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
        self.enqueue(Request::Edit(Command::ToggleTrackFocalRange {
            tracks,
            start,
            end,
        }))
    }

    /// Non-interactive lane overlays highlighting every visible focal range on
    /// `track`, covering both clips and empty lane time.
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
        let (accent, accent_text) = focal_colors();
        let track_id = track.id();
        let hairline = 1.0 / scale_factor.max(1.0);
        let lane_width = self
            .timeline_caches
            .drag_lanes
            .get(&track_id)
            .map_or(0.0, |lane| lane.width);
        let track_height = self.track_body_height(track_id);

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
            let pixel_width = lane_width * width_frac;
            let show_left_edge = start_frame >= viewport.start;
            let show_right_edge = end_frame <= viewport_end;
            let show_badge = (lane_width == 0.0 || pixel_width >= 18.0) && track_height >= 18.0;

            let overlay = div()
                .debug_selector(move || format!("focal-range-{}-{index}", track_id.value()))
                .absolute()
                .top_0()
                .bottom_0()
                .left(relative(left_frac))
                .w(relative(width_frac))
                .overflow_hidden()
                // Warm translucent amber wash over clips and empty lane time.
                .bg(Hsla::from(rgb(accent)).alpha(0.18))
                // Bold luminous top accent bar.
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .right_0()
                        .h(px(2.5))
                        .bg(rgb(accent)),
                )
                // Subtle bottom anchor rule.
                .child(
                    div()
                        .absolute()
                        .bottom_0()
                        .left_0()
                        .right_0()
                        .h(px(1.5))
                        .bg(Hsla::from(rgb(accent)).alpha(0.65)),
                )
                .when(show_left_edge, |el| {
                    el.child(
                        div()
                            .absolute()
                            .top_0()
                            .bottom_0()
                            .left_0()
                            .w(px(hairline))
                            .bg(Hsla::from(rgb(accent)).alpha(0.60)),
                    )
                })
                .when(show_right_edge, |el| {
                    el.child(
                        div()
                            .absolute()
                            .top_0()
                            .bottom_0()
                            .right_0()
                            .w(px(hairline))
                            .bg(Hsla::from(rgb(accent)).alpha(0.60)),
                    )
                })
                .when(show_badge, |el| {
                    el.child(
                        div()
                            .debug_selector(move || {
                                format!("focal-range-star-{}-{index}", track_id.value())
                            })
                            .absolute()
                            .top(px(4.0))
                            .left(px(4.0))
                            .w(px(13.0))
                            .h(px(13.0))
                            .rounded(px(2.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .bg(rgb(accent))
                            .text_color(rgb(accent_text))
                            .text_size(px(9.0))
                            .line_height(px(11.0))
                            .child(theme::text("★")),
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
        let synth_header_sel: &'static str =
            Box::leak(format!("focal-track-header-{}", synth.value()).into_boxed_str());
        let drums_header_sel: &'static str =
            Box::leak(format!("focal-track-header-{}", drums.value()).into_boxed_str());

        assert!(
            visual.debug_bounds(synth_range_sel).is_some(),
            "expected focal lane overlay over empty time"
        );
        assert!(
            visual.debug_bounds(synth_header_sel).is_some(),
            "expected synth track header to highlight at play mark beat 4"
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
}
