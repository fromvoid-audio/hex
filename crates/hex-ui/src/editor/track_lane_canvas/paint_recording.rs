//! Live audio and MIDI recording preview painting for `TrackLaneCanvas`.
use super::*;

pub(super) struct RecordingLayout {
    pub(super) bounds: Bounds<Pixels>,
    pub(super) viewport_end: u64,
    pub(super) lane_width: f32,
    pub(super) scale: f32,
    pub(super) stroke: f32,
    pub(super) track_height: f32,
}

impl TrackLaneCanvas {
    pub(super) fn paint_recording_preview(
        &self,
        active_theme: theme::ActiveTheme,
        track: &Track,
        layout: RecordingLayout,
        window: &mut Window,
        cx: &App,
    ) {
        let RecordingLayout {
            bounds,
            viewport_end,
            lane_width,
            scale,
            stroke,
            track_height,
        } = layout;
        let view = self.editor.read(cx);
        let audio = view
            .recording
            .audio
            .live_waveform(view.project_generation, self.track_id);
        let midi = view.live_midi_recording_preview_for_track(self.track_id);
        let (start, end, overdub) = if let Some(wave) = audio {
            let Some(start) = wave.timeline_start() else {
                return;
            };
            (start, start.saturating_add(wave.frames()), false)
        } else if let Some(live) = &midi {
            (live.start_frame, live.end_frame, live.clip.is_some())
        } else {
            return;
        };
        let vis_start = start.max(self.viewport.start);
        let vis_end = end.min(viewport_end);
        if vis_start >= vis_end {
            return;
        }
        let left_frac = (vis_start - self.viewport.start) as f64 / self.viewport.length as f64;
        let right_frac = (vis_end - self.viewport.start) as f64 / self.viewport.length as f64;
        let lane_left_f64 = f64::from(bounds.left());
        let snapped_left = snap_px(lane_left_f64 + left_frac * f64::from(lane_width), scale);
        let snapped_right = snap_px(lane_left_f64 + right_frac * f64::from(lane_width), scale);
        let clip_width = (snapped_right - snapped_left).max(stroke);
        let clip_bounds = Bounds::new(
            point(px(snapped_left), bounds.top()),
            size(px(clip_width), bounds.size.height),
        );

        let recording_color = Hsla::from(rgb(theme::color_in(
            active_theme,
            theme::PaletteRole::Recording,
        )));
        let header_height =
            px(super::super::clip_name::CLIP_NAME_HEIGHT).min(clip_bounds.size.height);
        let header_rect = Bounds::new(
            clip_bounds.origin,
            size(clip_bounds.size.width, header_height),
        );

        with_lane_layer(bounds, window, |window| {
            // For a brand-new recording clip, paint a translucent recording body;
            // when overdubbing an existing clip, keep the underlying notes visible.
            if !overdub {
                window.paint_quad(fill(clip_bounds, recording_color.opacity(0.18)));
                window.paint_quad(fill(header_rect, recording_color.opacity(0.75)));
            } else {
                window.paint_quad(fill(header_rect, recording_color.opacity(0.35)));
            }
            window.paint_quad(
                fill(clip_bounds, gpui::transparent_black())
                    .border_widths(Edges::all(px(stroke)))
                    .border_color(recording_color.opacity(0.9)),
            );
        });

        #[cfg(feature = "ui-test-support")]
        window.record_debug_bounds(
            if audio.is_some() {
                "live-audio-recording-clip"
            } else {
                "live-midi-recording-clip"
            },
            clip_bounds,
        );

        if track_height <= super::super::track_layout::HEADER_ONLY_HEIGHT {
            return;
        }
        let body_top = clip_bounds.top() + px(1.0 + super::super::clip_name::CLIP_NAME_HEIGHT);
        let body_bottom = (clip_bounds.bottom() - px(1.0)).max(body_top);
        if body_bottom <= body_top {
            return;
        }
        let body_bounds = Bounds::new(
            point(clip_bounds.left() + px(stroke), body_top),
            size(
                px((clip_width - 2.0 * stroke).max(0.0)),
                body_bottom - body_top,
            ),
        );
        let clipped_body = body_bounds.intersect(&window.content_mask().bounds);
        if clipped_body.is_empty() {
            return;
        }

        if let Some(wave) = audio {
            window.with_content_mask(
                Some(ContentMask {
                    bounds: clipped_body,
                }),
                |window| {
                    with_lane_layer(body_bounds, window, |window| {
                        waveform::paint_capture(
                            wave,
                            vis_start - start..vis_end - start,
                            body_bounds,
                            window,
                            active_theme,
                        );
                    });
                },
            );
            #[cfg(feature = "ui-test-support")]
            window.record_debug_bounds("live-audio-recording-waveform", body_bounds);
            return;
        }
        let Some(live) = midi.filter(|live| live.notes().next().is_some()) else {
            return;
        };
        let existing_pitches = live
            .clip
            .and_then(|id| track.midi_clips().iter().find(|c| c.id() == id))
            .into_iter()
            .flat_map(|clip| clip.notes().iter().map(hex_project::MidiNote::pitch));
        let fit = super::super::midi_thumbnail::PitchFit::from_pitches(
            existing_pitches.chain(live.notes().map(|(_, _, pitch, _)| pitch)),
        );
        let completed_color = Hsla::from(rgb(theme::color_in(
            active_theme,
            if live.clip.is_some() {
                theme::PaletteRole::ClipText
            } else {
                theme::PaletteRole::Text
            },
        )));
        let held_color = recording_color;

        window.with_content_mask(
            Some(ContentMask {
                bounds: clipped_body,
            }),
            |window| {
                with_lane_layer(body_bounds, window, |window| {
                    for (n_start, n_end, pitch, held) in live.notes() {
                        if let Some((x, w, pitch)) = super::super::midi_thumbnail::note_shape(
                            n_start, n_end, pitch, vis_start, vis_end,
                        ) && let Some(rect) = super::super::midi_thumbnail::paint_bounds(
                            body_bounds,
                            x,
                            w,
                            pitch,
                            fit,
                            scale,
                        ) {
                            let color = if held { held_color } else { completed_color };
                            window.paint_quad(fill(rect, color));
                        }
                    }
                });
            },
        );

        #[cfg(feature = "ui-test-support")]
        window.record_debug_bounds("live-midi-recording-notes", body_bounds);
    }
}
