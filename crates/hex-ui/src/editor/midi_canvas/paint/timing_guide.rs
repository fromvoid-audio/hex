//! The early or late guide between a freely dragged note and its grid line.
use super::*;
use crate::editor::midi_drag::TimingOffset;
use crate::editor::timing_gradient::timing_gradient;
use gpui::Pixels;

pub(in crate::editor::midi_canvas) struct TimingGuide {
    offset: TimingOffset,
    pub(super) pitch: u8,
}

impl EditorView {
    /// Only the held gesture shows a guide, never a released preview.
    pub(super) fn midi_timing_guide(&self) -> Option<TimingGuide> {
        if let Some(note) = &self.midi_editor.note_gesture {
            return Some(TimingGuide {
                offset: note.timing_offset()?,
                pitch: note.preview.pitch,
            });
        }
        let (note, offset) = self.midi_editor.group_gesture.as_ref()?.timing_offset()?;
        Some(TimingGuide {
            offset,
            pitch: note.pitch,
        })
    }
}

impl TimingGuide {
    /// `band` is the top and height of the note's body inside `roll`.
    pub(super) fn paint(
        &self,
        roll: Bounds<Pixels>,
        beat_start: i128,
        beat_span: BeatTime,
        band: (f32, f32),
        theme: theme::ActiveTheme,
        window: &mut Window,
    ) {
        let width = f32::from(roll.size.width);
        let x = |raw: i128| ((raw - beat_start) as f64 / beat_span.raw() as f64) as f32 * width;
        let (start, line) = (x(self.offset.start), x(self.offset.line));
        let bounds = Bounds::new(
            point(
                roll.origin.x + px(start.min(line)),
                roll.origin.y + px(band.0),
            ),
            size(px((start - line).abs()), px(band.1)),
        );
        #[cfg(all(test, feature = "ui-test-support"))]
        window.record_debug_bounds("midi-timing-guide", bounds);
        // Clip instead of cropping, so the fade keeps its shape at the view edge.
        window.with_content_mask(Some(gpui::ContentMask { bounds: roll }), |window| {
            window.paint_quad(fill(
                bounds,
                timing_gradient(self.offset.fraction, start < line, theme),
            ));
        });
    }
}
