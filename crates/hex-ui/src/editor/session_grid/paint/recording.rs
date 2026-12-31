//! Draw the current take directly into its Console cell, without a project edit.
use super::super::*;
use crate::editor::midi_thumbnail::{PitchFit, note_shape, paint_bounds};

impl EditorView {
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
