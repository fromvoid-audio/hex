//! Pointer feedback comes only from held previews. Pending receipts retain
//! editor geometry after release, but never keep a pointer label alive.
use super::super::{
    EditorView,
    midi_drag::{GestureKind, HitKind},
};
use crate::theme;
use gpui::{Window, div, prelude::*, px, rgb};
use hex_project::BeatTime;

fn beats(before: u64, after: u64, prefix: u64) -> String {
    // Prefix extension translates storage coordinates without moving the note.
    let delta = i128::from(after) - i128::from(prefix) - i128::from(before);
    let scale = i128::from(BeatTime::ONE.raw());
    let sign = if delta < 0 { "-" } else { "+" };
    // Ten decimal places distinguish adjacent Q32.32 values even far from zero.
    let digits = (delta.abs() * 10_000_000_000 + scale / 2) / scale;
    let whole = digits / 10_000_000_000;
    let fraction = digits % 10_000_000_000;
    let number = format!("{whole}.{fraction:010}");
    format!(
        "{sign}{} beats",
        number.trim_end_matches('0').trim_end_matches('.')
    )
}

fn place(pointer: f32, span: f32, size: f32, before: bool) -> f32 {
    let low = pointer - size - 14.;
    let high = pointer + 14.;
    let preferred = if (before && low >= 0.) || high + size > span {
        low
    } else {
        high
    };
    preferred.clamp(0., (span - size).max(0.))
}

impl EditorView {
    pub(in crate::editor) fn precision_text(&self) -> Option<String> {
        if let Some(delta) = self
            .held_gain_delta()
            .or_else(|| self.held_event_gain_delta())
        {
            return Some(format!("{:+.3} db", f64::from(delta) / 1000.));
        }
        if let Some(delta) = self.held_audio_edge_delta() {
            return Some(format!("{delta:+} samples"));
        }
        if let Some(g) = self.midi_editor.group_gesture.as_ref() {
            let original = *g.shared_originals().first()?;
            let preview = g.preview(original.id)?;
            return Some(if g.kind() == HitKind::ResizeTrailing {
                beats(original.duration, preview.duration, 0)
            } else {
                beats(original.start, preview.start, g.source_prefix())
            });
        }
        let g = self.midi_editor.note_gesture.as_ref()?;
        Some(if matches!(g.kind, GestureKind::ResizeTrailing { .. }) {
            beats(g.original.duration, g.preview.duration, 0)
        } else {
            beats(g.original.start, g.preview.start, g.source_prefix)
        })
    }

    pub(super) fn precision_label(&self, window: &Window, cx: &gpui::App) -> Option<gpui::Div> {
        let text = self.precision_text()?;
        let theme = theme::ActiveTheme::get(cx);
        let point = window.mouse_position();
        let size = window.viewport_size();
        let width = (text.len() as f32 * 7. + 16.).min(f32::from(size.width));
        Some(
            div()
                .absolute()
                .debug_selector(|| "precision-delta".into())
                .left(px(place(point.x.into(), size.width.into(), width, false)))
                .top(px(place(point.y.into(), size.height.into(), 22., true)))
                .w(px(width))
                .h(px(22.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(4.))
                .border_1()
                .border_color(rgb(theme.color(theme::PaletteRole::Border)))
                .bg(rgb(theme.color(theme::PaletteRole::Surface)))
                .text_color(rgb(theme.color(theme::PaletteRole::Text)))
                .text_size(px(11.))
                .whitespace_nowrap()
                .child(theme::text(text)),
        )
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
mod tests {
    use super::*;
    #[test]
    fn signed_timing_removes_storage_prefix_and_preserves_small_changes() {
        let one = BeatTime::ONE.raw();
        assert_eq!(beats(one, one + one / 4, 0), "+0.25 beats");
        assert_eq!(beats(0, one / 2, one), "-0.5 beats");
        assert_eq!(beats(u64::MAX, u64::MAX - 1, 0), "-0.0000000002 beats");
        assert_eq!(beats(one, one, 0), "+0 beats");
        assert_eq!(beats(0, 10 * one, 0), "+10 beats");
    }
    #[test]
    fn feedback_flips_at_the_window_edges_and_clamps_outside() {
        assert_eq!(place(390., 400., 90., false), 286.);
        assert_eq!(place(4., 300., 22., true), 18.);
        assert_eq!(place(-190., 300., 22., true), 0.);
        assert_eq!(place(901., 300., 22., true), 278.);
    }
}
