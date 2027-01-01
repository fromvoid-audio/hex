//! A new Console take has no clip ID until commit. Show the recorder's
//! read-only contents in the clip frame without creating a temporary edit.
use super::*;
use crate::editor::{
    PitchViewport,
    clip_chrome::{Content, TOOLBAR_HEIGHT},
    midi_recording::{LiveMidiRecordingPreview, cell_preview_span},
    waveform, zoom_fit,
};
use gpui::{Bounds, Pixels, Window, fill, point, relative, size};
use theme::PaletteRole;

impl EditorView {
    pub(super) fn recording_clip_editor(&self, window: &Window, cx: &Context<Self>) -> Option<Div> {
        if self.mode != EditorMode::Session {
            return None;
        }
        let (track, scene) = self.session_grid.selected_cell?;
        let project = &self.state.as_ref()?.project;
        if project.session_cell(track, scene).is_some() {
            return None;
        }
        let wave = self
            .recording
            .audio
            .waveform_for(self.project_generation, track, Some(scene));
        if self.recording_cell() != Some((track, scene)) && wave.is_none() {
            return None;
        }
        let owner = project.track(track)?;
        let rate = project.sample_rate();
        let (kind, label, selector, frames, pitches) = if owner.instrument().is_some() {
            let live = self.live_midi_recording_preview_for_cell(track, scene, None);
            let frames = live.as_ref().map_or(0, |(live, _)| {
                live.end_frame.saturating_sub(live.start_frame)
            });
            let pitches = live
                .as_ref()
                .and_then(|(live, _)| {
                    let (low, high) = live
                        .notes()
                        .fold((127, 0), |(low, high), (_, _, pitch, _)| {
                            (low.min(pitch), high.max(pitch))
                        });
                    zoom_fit::note_rows(low, high)
                })
                .unwrap_or(PitchViewport::DEFAULT);
            (
                Content::Midi,
                "midi",
                "recording-editor-notes",
                frames,
                Some(pitches),
            )
        } else {
            (
                Content::ConsoleAudio,
                "audio",
                "recording-editor-waveform",
                wave.map_or(0, |w| {
                    w.frames()
                        .saturating_sub(self.recording.audio.cell_waveform_start())
                }),
                None,
            )
        };
        let span = cell_preview_span(rate, frames);
        let palette = theme::ActiveTheme::get(cx);
        let color = theme::clip_activity_fill(
            palette,
            owner.color(),
            hex_project::ClipFlavor::default(),
            false,
            true,
        );
        let title = self
            .clip_editor_title(kind, color, true, cx)
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .truncate()
                    .child(theme::text(owner.name())),
            )
            .child(theme::text(label));
        let width = self
            .audio_detail
            .detail_resize
            .inspector_width(self.workspace_body_width(window));
        let inspector = self
            .clip_editor_inspector(kind, width, cx)
            .child(title)
            .child(
                div()
                    .flex()
                    .justify_between()
                    .p_2()
                    .text_xs()
                    .child(
                        div()
                            .text_color(rgb(palette.color(PaletteRole::Recording)))
                            .child(match self.count_remaining() {
                                Some(n) => theme::text(format!("pre-roll · {n}")),
                                None => theme::text("● recording"),
                            }),
                    )
                    .child(theme::text(format!(
                        "{:.1} s",
                        frames as f64 / f64::from(rate.max(1))
                    ))),
            );
        let editor = cx.entity();
        let body = canvas(
            |_, _, _| (),
            move |bounds, _, window, cx| {
                let view = editor.read(cx);
                let width = f32::from(bounds.size.width);
                if width < 1.0 || bounds.size.height <= px(0.) {
                    return;
                }
                let mut line = bounds;
                line.size.width = px(1.);
                for tick in 1..4 {
                    line.origin.x = bounds.left() + px(width * tick as f32 / 4.);
                    window.paint_quad(fill(line, rgb(palette.color(PaletteRole::Grid))));
                }
                if let Some(pitches) = pitches {
                    if let Some((live, _)) =
                        view.live_midi_recording_preview_for_cell(track, scene, None)
                    {
                        paint_notes(&live, pitches, span, bounds, palette, window);
                    }
                } else if let Some(wave) =
                    view.recording
                        .audio
                        .waveform_for(view.project_generation, track, Some(scene))
                {
                    let start = view.recording.audio.cell_waveform_start();
                    waveform::paint_capture(
                        wave,
                        start..start.saturating_add(span),
                        bounds,
                        window,
                        palette,
                    );
                }
                line.origin.x =
                    bounds.left() + px((width * frames as f32 / span as f32).min(width - 1.));
                window.paint_quad(fill(line, rgb(palette.color(PaletteRole::Recording))));
            },
        )
        .size_full();
        let timeline = div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(rgb(palette.color(PaletteRole::Background)))
            .child(time_ruler(span, rate, palette))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .debug_selector(move || selector.into())
                    .child(body),
            );
        let timeline = div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .children(pitches.map(|rows| pitch_labels(rows, palette)))
            .child(timeline);
        Some(self.clip_editor_frame(
            kind,
            self.audio_detail.detail_body_height,
            inspector,
            timeline,
            cx,
        ))
    }
}

fn time_ruler(span: u64, rate: u32, palette: theme::ActiveTheme) -> Div {
    let seconds = span as f64 / f64::from(rate.max(1));
    div()
        .h(px(TOOLBAR_HEIGHT))
        .flex_shrink_0()
        .flex()
        .items_center()
        .bg(rgb(palette.color(PaletteRole::Surface)))
        .text_color(rgb(palette.color(PaletteRole::Muted)))
        .text_xs()
        .children((0..4).map(|tick| {
            div()
                .w(relative(0.25))
                .pl(px(4.))
                .overflow_hidden()
                .child(theme::text(format!(
                    "{:.1} s",
                    seconds * f64::from(tick) / 4.
                )))
        }))
}

fn pitch_labels(pitches: PitchViewport, palette: theme::ActiveTheme) -> Div {
    div()
        .mt(px(TOOLBAR_HEIGHT))
        .w(px(32.))
        .flex_shrink_0()
        .relative()
        .overflow_hidden()
        .text_size(px(9.))
        .text_color(rgb(palette.color(PaletteRole::Muted)))
        .children(pitches.coverage().filter(|p| p % 12 == 0).filter_map(|p| {
            let top = pitches.note_top(p)?;
            Some(
                div()
                    .absolute()
                    .left(px(3.))
                    .top(relative(top))
                    .child(theme::text(format!("c{}", i16::from(p) / 12 - 2))),
            )
        }))
}

fn paint_notes(
    live: &LiveMidiRecordingPreview<'_>,
    pitches: PitchViewport,
    span: u64,
    bounds: Bounds<Pixels>,
    palette: theme::ActiveTheme,
    window: &mut Window,
) {
    let height = bounds.size.height;
    for pitch in pitches.coverage() {
        if let Some(top) = pitches.note_top(pitch) {
            let role = if pitch % 12 == 0 {
                PaletteRole::Border
            } else {
                PaletteRole::Grid
            };
            window.paint_quad(fill(
                Bounds::new(
                    point(bounds.left(), bounds.top() + height * top),
                    size(bounds.size.width, px(1.)),
                ),
                rgb(palette.color(role)),
            ));
        }
    }
    let width = f32::from(bounds.size.width);
    let x =
        |frame: u64| width * (frame.saturating_sub(live.start_frame) as f64 / span as f64) as f32;
    for (first, last, pitch, _) in live.notes() {
        let Some((top, bottom)) = pitches.visible_row(pitch) else {
            continue;
        };
        let left = x(first).min(width - 1.);
        let rect = Bounds::new(
            point(bounds.left() + px(left), bounds.top() + height * top),
            size(
                px((x(last) - left).max(1.)),
                (height * (bottom - top) - px(1.)).max(px(1.)),
            ),
        );
        window.paint_quad(fill(rect, rgb(palette.color(PaletteRole::Primary))));
    }
}
