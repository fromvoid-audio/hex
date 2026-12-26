//! The early or late guide between a freely dragged note and its grid line.
use super::*;
use crate::editor::midi_drag::TimingOffset;
use gpui::{Pixels, Rgba, linear_color_stop, linear_gradient};

const LINE_OPACITY: f32 = 0.88;
const NOTE_OPACITY: f32 = 0.22;
/// Fractions of a grid step where the hue is purely green, amber and red.
const HUE_STAGES: [f32; 3] = [0.10, 0.25, 0.45];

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
        let hue = hue(self.offset.fraction, theme);
        let (left, right) = if start < line {
            (NOTE_OPACITY, LINE_OPACITY)
        } else {
            (LINE_OPACITY, NOTE_OPACITY)
        };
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
                linear_gradient(
                    90.0,
                    linear_color_stop(hue.opacity(left), 0.0),
                    linear_color_stop(hue.opacity(right), 1.0),
                ),
            ));
        });
    }
}

fn hue(fraction: f32, theme: theme::ActiveTheme) -> gpui::Hsla {
    let [green, amber, red] = [
        theme::PaletteRole::Success,
        theme::PaletteRole::Warning,
        theme::PaletteRole::Error,
    ]
    .map(|role| rgb(theme.color(role)));
    let [near, middle, far] = HUE_STAGES;
    let color = if fraction <= middle {
        blend(green, amber, (fraction - near) / (middle - near))
    } else {
        blend(amber, red, (fraction - middle) / (far - middle))
    };
    color.into()
}

fn blend(from: Rgba, to: Rgba, amount: f32) -> Rgba {
    let amount = amount.clamp(0.0, 1.0);
    let mix = |from: f32, to: f32| from + (to - from) * amount;
    Rgba {
        r: mix(from.r, to.r),
        g: mix(from.g, to.g),
        b: mix(from.b, to.b),
        a: 1.0,
    }
}
