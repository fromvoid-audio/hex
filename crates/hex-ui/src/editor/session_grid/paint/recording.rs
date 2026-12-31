//! Draw the current take directly into its Console cell, without a project edit.
use super::super::*;
use crate::editor::midi_thumbnail::{PitchFit, note_shape, paint_bounds};

impl EditorView {
    pub(super) fn console_recording_peaks(
        &self,
        track: TrackId,
        scene: SceneId,
        fill: u32,
        cx: &Context<Self>,
    ) -> Option<Div> {
        let current = self.scene_waveform(track, scene);
        self.recording
            .audio
            .waveform_for(self.project_generation, track, Some(scene))
            .or(current.as_deref())?;
        let editor = cx.entity();
        let theme = theme::ActiveTheme::get(cx);
        let (ink, _) = theme::clip_note_preview_ink(theme, fill, true);
        let canvas = gpui::canvas(
            |_, _, _| (),
            move |bounds, _, window, cx| {
                let view = editor.read(cx);
                let current = view.scene_waveform(track, scene);
                let Some(wave) = view
                    .recording
                    .audio
                    .waveform_for(view.project_generation, track, Some(scene))
                    .or(current.as_deref())
                else {
                    return;
                };
                let width = f32::from(bounds.size.width);
                let start = view.recording.audio.cell_waveform_start();
                let frames = wave.frames().saturating_sub(start);
                if width < 1.0 || frames == 0 {
                    return;
                }
                let half = bounds.size.height * 0.46;
                let scale = width / frames as f32;
                window.with_content_mask(Some(gpui::ContentMask { bounds }), |window| {
                    for (range, peak) in wave.overview() {
                        if range.end <= start {
                            continue;
                        }
                        let [low, high] = if range.start < start {
                            let Some(partial) = wave.extrema(start..range.end) else {
                                continue;
                            };
                            partial
                        } else {
                            peak
                        };
                        let x = (range.start.saturating_sub(start) as f32 * scale)
                            .floor()
                            .min(width - 1.0);
                        let right = ((range.end - start) as f32 * scale).ceil();
                        let top = bounds.center().y - half * high.clamp(-1.0, 1.0);
                        let bottom = bounds.center().y - half * low.clamp(-1.0, 1.0);
                        let rect = gpui::Bounds::new(
                            gpui::point(bounds.left() + px(x), top),
                            gpui::size(px((right - x).max(1.0)), (bottom - top).max(px(1.0))),
                        );
                        window.paint_quad(gpui::fill(rect, rgb(ink)));
                    }
                });
            },
        )
        .size_full();
        Some(
            div()
                .flex_1()
                .min_w_0()
                .h(px(18.))
                .mr(px(6.))
                .debug_selector(|| "console-recording-waveform".into())
                .child(canvas),
        )
    }

    pub(super) fn console_recording_notes(
        &self,
        track: TrackId,
        scene: SceneId,
        clip: Option<ClipId>,
        fill: u32,
        cx: &Context<Self>,
    ) -> Option<Div> {
        self.live_midi_recording_preview_for_cell(track, scene, clip)?;
        let editor = cx.entity();
        let theme = theme::ActiveTheme::get(cx);
        let (ink, _) = theme::clip_note_preview_ink(theme, fill, true);
        let cursor = theme::color_in(theme, theme::PaletteRole::Recording);
        let canvas = gpui::canvas(
            |_, _, _| (),
            move |bounds, _, window, cx| {
                let view = editor.read(cx);
                let Some((live, end)) =
                    view.live_midi_recording_preview_for_cell(track, scene, clip)
                else {
                    return;
                };
                let width = f32::from(bounds.size.width);
                let start = live.start_frame;
                if width < 1.0 || end <= start {
                    return;
                }
                let fit = PitchFit::from_pitches(live.cell_notes().map(|(_, _, pitch, _)| pitch));
                let pixel = 1.0 / width;
                let scale = window.scale_factor();
                window.with_content_mask(Some(gpui::ContentMask { bounds }), |window| {
                    let progress =
                        live.end_frame.saturating_sub(start) as f32 / (end - start) as f32;
                    let mut line = bounds;
                    line.origin.x += px((width * progress).min(width - 1.0));
                    line.size.width = px(1.0);
                    window.paint_quad(gpui::fill(line, rgb(cursor)));
                    for (first, last, pitch, _) in live.cell_notes() {
                        let Some((x, w, pitch)) = note_shape(first, last, pitch, start, end) else {
                            continue;
                        };
                        // Keep even short taps visible after zooming out.
                        let x = x.min(1.0 - pixel);
                        let w = w.max(pixel).min(1.0 - x);
                        if let Some(rect) = paint_bounds(bounds, x, w, pitch, fit, scale) {
                            window.paint_quad(gpui::fill(rect, rgb(ink)));
                        }
                    }
                });
            },
        )
        .size_full();
        Some(
            div()
                .flex_1()
                .min_w_0()
                .h(px(18.0))
                .mr(px(6.0))
                .debug_selector(|| "console-recording-notes".to_owned())
                .child(canvas),
        )
    }
}
