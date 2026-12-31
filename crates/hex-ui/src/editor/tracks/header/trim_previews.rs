//! Live MIDI and audio edge-trim preview overlays rendered inside an Arrangement track row.
use super::super::*;

impl EditorView {
    pub(super) fn midi_trim_preview_overlay(
        &self,
        state: &ViewState,
        track: &Track,
        only: Option<hex_project::ClipId>,
        timeline: super::RowOverlayTimeline<'_>,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let super::RowOverlayTimeline {
            viewport,
            viewport_end,
            grid,
            scale_factor,
        } = timeline;
        let track_id = track.id();
        let (clip, preview) = self.midi_trim_display(track_id, only)?;
        let start_beat = preview.start();
        let end_beat = start_beat
            .raw()
            .checked_add(preview.length().raw())
            .map(BeatTime::from_raw)?;
        let (Ok(start), Ok(end)) = (
            state.project.tempo_map().beat_to_frame(start_beat),
            state.project.tempo_map().beat_to_frame(end_beat),
        ) else {
            return None;
        };
        let visible_start = start.max(viewport.start);
        let visible_end = end.min(viewport_end);
        if visible_start >= visible_end {
            return None;
        }
        let left = (visible_start - viewport.start) as f64 / viewport.length as f64;
        let width = (visible_end - visible_start) as f64 / viewport.length as f64;
        let pixel_width = self
            .timeline_caches
            .drag_lanes
            .get(&track_id)
            .map_or(0.0, |lane| {
                crate::editor::trim::rendered_clip_width(lane.width, width)
            });
        let has_border = hex_widgets::rectangle_border_width(pixel_width) > 0.0;
        let active_theme = theme::ActiveTheme::get(cx);
        let active = clip.active();
        let detail_opacity = theme::clip_detail_opacity(active);
        let fill =
            theme::clip_activity_fill(active_theme, track.color(), clip.flavor(), false, active);
        let color = theme::clip_activity_outline(
            active_theme,
            active,
            if self.clip_is_selected(clip.id()) {
                theme::PaletteRole::Primary
            } else {
                theme::PaletteRole::ClipOutline
            },
        );
        let notched = has_border && visible_end == end;
        let mut overlay = hex_widgets::rectangle_surface(left as f32, width as f32, pixel_width)
            .left_0()
            .w_full()
            .border_l(px(
                if hex_widgets::rectangle_border_width(pixel_width) > 0.0 {
                    1.0 / scale_factor.max(1.0)
                } else {
                    0.0
                },
            ))
            .border_r(px(0.0))
            .id(("midi-trim-live-preview", track_id.value()))
            .debug_selector(|| "midi-trim-live-preview".to_owned())
            .border_color(rgb(color))
            .bg(rgb(fill))
            .when(has_border, |overlay| {
                overlay
                    .bg(gpui::transparent_black())
                    .border_color(gpui::transparent_black())
            })
            .children(
                aligned_clip_grid_layer(
                    active_theme,
                    grid,
                    visible_start,
                    visible_end,
                    1.0 / scale_factor.max(1.0),
                    hex_widgets::rectangle_border_width(pixel_width) > 0.0,
                )
                .map(|grid| grid.opacity(detail_opacity)),
            );
        let looping = preview.looping(&clip);
        if self.track_body_height(track_id) > crate::editor::track_layout::HEADER_ONLY_HEIGHT {
            let shapes = midi_trim_note_shapes(
                &state.project,
                &clip,
                preview,
                visible_start,
                visible_end,
                crate::editor::midi_loop_notes::merge_frames(
                    visible_end - visible_start,
                    pixel_width,
                    scale_factor,
                ),
            );
            // Keep the resting clip's zoom so the drag doesn't
            // change note thickness.
            let fit = crate::editor::midi_loop_notes::sounding_fit(&clip);
            let note_ink =
                crate::editor::midi_loop_notes::NoteInks::new(active_theme, fill, active);
            let (notes, _) = midi_note_canvas(
                || "midi-trim-preview-notes".to_owned(),
                shapes,
                fit,
                note_ink,
                None,
            );
            overlay = overlay.child(clip_waveform_body(notes));
        }
        overlay = overlay.child(self.clip_name_preview_header(
            crate::editor::clip_name::ClipNameHeader {
                track: track_id,
                clip: clip.id(),
                name: clip.name(),
                fill,
                active,
                notched,
            },
            has_border,
            cx,
        ));
        overlay = overlay.when(looping, |overlay| {
            overlay.child(
                loop_handles::midi_markers(
                    &clip,
                    Some(preview),
                    &state.project,
                    visible_start,
                    visible_end,
                    active_theme,
                )
                .opacity(detail_opacity),
            )
        });
        let framed_clip = if has_border {
            crate::editor::clip_boundary::backdrop_shell(
                overlay,
                left as f32,
                width as f32,
                crate::editor::clip_boundary::Backdrop {
                    body: fill,
                    header: fill,
                    outline: color,
                    hover_outline: color,
                    stroke: 1.0 / scale_factor.max(1.0),
                    header_height: crate::editor::clip_name::CLIP_NAME_HEIGHT,
                    header_gradient: crate::editor::clip_header_loop::midi(
                        &clip,
                        Some(preview),
                        state.project.tempo_map(),
                        visible_start..visible_end,
                        pixel_width * scale_factor,
                    ),
                    notch: crate::editor::clip_boundary::Notch::new(notched),
                },
                true,
                || "midi-trim-preview-trailing".into(),
            )
        } else {
            clip_boundary_shell(
                overlay,
                BoundaryShell {
                    left: left as f32,
                    width: width as f32,
                    stroke: 1.0 / scale_factor.max(1.0),
                    color,
                    hover: color,
                    visible: true,
                    native_leading: hex_widgets::rectangle_border_width(pixel_width) > 0.0,
                    bottom_inset: 0.0,
                },
                || "midi-trim-preview-trailing".into(),
            )
        };
        Some(framed_clip)
    }

    pub(super) fn audio_trim_preview_overlay(
        &self,
        state: &ViewState,
        track: &Track,
        only: Option<hex_project::ClipId>,
        timeline: super::RowOverlayTimeline<'_>,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let super::RowOverlayTimeline {
            viewport,
            viewport_end,
            grid,
            scale_factor,
        } = timeline;
        let track_id = track.id();
        let (original_clip, preview_clip) = self.audio_trim_display(track_id, only)?;
        let preview_start = preview_clip.start();
        let preview_end = preview_start.checked_add(preview_clip.duration())?;
        let visible_start = preview_start.max(viewport.start);
        let visible_end = preview_end.min(viewport_end);
        if visible_start >= visible_end {
            return None;
        }
        let left = (visible_start - viewport.start) as f64 / viewport.length as f64;
        let width = (visible_end - visible_start) as f64 / viewport.length as f64;
        let pixel_width = self
            .timeline_caches
            .drag_lanes
            .get(&track_id)
            .map_or(0.0, |lane| {
                crate::editor::trim::rendered_clip_width(lane.width, width)
            });
        let has_border = hex_widgets::rectangle_border_width(pixel_width) > 0.0;
        let active_theme = theme::ActiveTheme::get(cx);
        let active = preview_clip.active();
        let detail_opacity = theme::clip_detail_opacity(active);
        let fill = theme::clip_activity_fill(
            active_theme,
            track.color(),
            preview_clip.flavor(),
            false,
            active,
        );
        let color = theme::clip_activity_outline(
            active_theme,
            active,
            if self.clip_is_selected(original_clip.id()) {
                theme::PaletteRole::Primary
            } else {
                theme::PaletteRole::ClipOutline
            },
        );
        let notched = has_border && visible_end == preview_end;
        let mut preview = hex_widgets::rectangle_surface(left as f32, width as f32, pixel_width)
            .left_0()
            .w_full()
            .border_l(px(
                if hex_widgets::rectangle_border_width(pixel_width) > 0.0 {
                    1.0 / scale_factor.max(1.0)
                } else {
                    0.0
                },
            ))
            .border_r(px(0.0))
            .id(("trim-live-preview", track_id.value()))
            .debug_selector(|| "trim-live-preview".to_owned())
            .border_color(rgb(color))
            .bg(rgb(fill))
            .when(has_border, |preview| {
                preview
                    .bg(gpui::transparent_black())
                    .border_color(gpui::transparent_black())
            })
            .children(
                aligned_clip_grid_layer(
                    active_theme,
                    grid,
                    visible_start,
                    visible_end,
                    1.0 / scale_factor.max(1.0),
                    hex_widgets::rectangle_border_width(pixel_width) > 0.0,
                )
                .map(|grid| grid.opacity(detail_opacity)),
            );
        let looping = loop_handles::audio_repeats(&preview_clip);
        if self.track_body_height(track_id) > crate::editor::track_layout::HEADER_ONLY_HEIGHT
            && let Some(waveform) = crate::editor::waveform::preview_waveform_view_cached(
                &state.project,
                crate::editor::waveform::WaveformPreview {
                    original: &original_clip,
                    preview: &preview_clip,
                    tempo: state.project.tempo_map(),
                    asset: state.waveforms.get(&original_clip.asset()),
                    prepared: state.audio_clip_waveforms.get(&original_clip.id()),
                    ink: theme::waveform_ink_for_fill(fill),
                },
                visible_start,
                visible_end,
                std::rc::Rc::clone(&self.timeline_caches.waveform_geometry_cache),
                self.waveform_grid(track_id, viewport, scale_factor),
            )
            .or_else(|| {
                self.trimmed_accepted_waveform(
                    state,
                    &original_clip,
                    crate::editor::tracks::clip_paint::AudioClipBodySpec {
                        clip: &preview_clip,
                        visible: visible_start..visible_end,
                        grid: self.waveform_grid(track_id, viewport, scale_factor),
                        ink: theme::waveform_ink_for_fill(fill),
                    },
                )
            })
        {
            preview = preview.child(clip_waveform_body(waveform));
        }
        let fade = preview_clip.retained_fade();
        if self.track_body_height(track_id) > crate::editor::track_layout::HEADER_ONLY_HEIGHT
            && !fade.is_neutral()
        {
            let samples = if preview_clip.audio_edit().is_some() {
                crate::editor::waveform::projected_fade_envelope_samples(
                    &preview_clip,
                    state.project.tempo_map(),
                    visible_start,
                    visible_end,
                    None,
                )
                .unwrap_or_default()
            } else {
                fade_envelope_samples(fade, preview_start, visible_start, visible_end)
            };
            if samples.len() >= 2 {
                preview = preview.child(clip_fade_layer(
                    preview_clip.id(),
                    samples,
                    self.interaction.fade_key_held,
                    active,
                ));
            }
        }
        preview = preview.child(self.clip_name_preview_header(
            crate::editor::clip_name::ClipNameHeader {
                track: track_id,
                clip: original_clip.id(),
                name: original_clip.name(),
                fill,
                active,
                notched,
            },
            has_border,
            cx,
        ));
        preview = preview.when(looping, |preview| {
            preview.child(
                loop_handles::audio_markers(
                    &preview_clip,
                    &state.project,
                    visible_start,
                    visible_end,
                    active_theme,
                )
                .opacity(detail_opacity),
            )
        });
        let framed_clip = if has_border {
            crate::editor::clip_boundary::backdrop_shell(
                preview,
                left as f32,
                width as f32,
                crate::editor::clip_boundary::Backdrop {
                    body: fill,
                    header: fill,
                    outline: color,
                    hover_outline: color,
                    stroke: 1.0 / scale_factor.max(1.0),
                    header_height: crate::editor::clip_name::CLIP_NAME_HEIGHT,
                    header_gradient: crate::editor::clip_header_loop::audio(
                        &preview_clip,
                        state.project.tempo_map(),
                        visible_start..visible_end,
                        pixel_width * scale_factor,
                    ),
                    notch: crate::editor::clip_boundary::Notch::new(notched),
                },
                true,
                || "trim-preview-trailing".into(),
            )
        } else {
            clip_boundary_shell(
                preview,
                BoundaryShell {
                    left: left as f32,
                    width: width as f32,
                    stroke: 1.0 / scale_factor.max(1.0),
                    color,
                    hover: color,
                    visible: true,
                    native_leading: hex_widgets::rectangle_border_width(pixel_width) > 0.0,
                    bottom_inset: 0.0,
                },
                || "trim-preview-trailing".into(),
            )
        };
        Some(framed_clip)
    }
}
