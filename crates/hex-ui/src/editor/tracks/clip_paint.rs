//! Audio/MIDI clip body painting, fade/grid layers, waveform source resolution and clip views.
use super::*;

mod audio_clip;
mod clip_view;
mod fallback_lane;
mod lane_overlays;

pub(super) use audio_clip::{AudioClipBodySpec, ClipDragContentSpec};

pub(super) fn midi_note_body(
    clip: hex_project::ClipId,
    shapes: impl IntoIterator<Item = (f32, f32, crate::editor::midi_loop_notes::NoteRow)>,
    fit: crate::editor::midi_thumbnail::PitchFit,
    note_color: crate::editor::midi_loop_notes::NoteInks,
    dragging: bool,
    following: Option<crate::editor::midi_loop_notes::FollowingTiles>,
) -> (Div, usize) {
    midi_note_canvas(
        move || {
            format!(
                "clip-{}notes-{}",
                if dragging { "drag-" } else { "" },
                clip.value()
            )
        },
        shapes,
        fit,
        note_color,
        following,
    )
}

/// Paint display-only note shapes in one canvas, so every visible note is
/// kept without asking layout and interactivity to traverse one Div per
/// rectangle. `selector` names the note layer for rendered inspection.
/// `shapes` are sorted by row and onset; `following` is the tiled loop, if
/// any, drawn after them.
pub(in crate::editor) fn midi_note_canvas(
    selector: impl Fn() -> String + 'static,
    shapes: impl IntoIterator<Item = (f32, f32, crate::editor::midi_loop_notes::NoteRow)>,
    fit: crate::editor::midi_thumbnail::PitchFit,
    note_color: crate::editor::midi_loop_notes::NoteInks,
    following: Option<crate::editor::midi_loop_notes::FollowingTiles>,
) -> (Div, usize) {
    let shapes: Vec<_> = shapes.into_iter().collect();
    let count = shapes.len();
    if count == 0 {
        // Empty clips have no rectangles to submit.
        return (div().absolute().inset_0(), 0);
    }
    let notes = div().absolute().inset_0().child(
        div().debug_selector(selector).absolute().inset_0().child(
            canvas(
                |_, _, _| (),
                move |bounds, _, window, _| {
                    let scale = window.scale_factor();
                    let mut notes: Vec<_> = shapes
                        .iter()
                        .filter_map(|&(x, width, row)| {
                            crate::editor::midi_thumbnail::paint_bounds(
                                bounds, x, width, row.pitch, fit, scale,
                            )
                            .map(|note| (note, row))
                        })
                        .collect();
                    crate::editor::midi_thumbnail::separate_notes(&mut notes, scale, |row| {
                        following.as_ref()?.first_left(row, bounds, scale)
                    });
                    for (note, row) in notes {
                        window.paint_quad(gpui::fill(note, note_color.color(row.active)));
                    }
                },
            )
            .absolute()
            .inset_0(),
        ),
    );
    (notes, count)
}

pub(super) fn clip_fade_layer(
    clip: hex_project::ClipId,
    samples: Vec<(f32, f32)>,
    editing: bool,
    clip_active: bool,
) -> impl IntoElement + use<> {
    audio_fade_layer(samples, editing, clip_active)
        .debug_selector(move || format!("clip-fade-shade-{}", clip.value()))
}

pub(in crate::editor) fn audio_fade_layer(
    samples: Vec<(f32, f32)>,
    editing: bool,
    clip_active: bool,
) -> Div {
    div()
        .child(
            canvas(
                |_, _, _| (),
                move |bounds, _, window, _| {
                    let left = f32::from(bounds.origin.x);
                    let top = f32::from(bounds.origin.y);
                    let width = f32::from(bounds.size.width);
                    let height = f32::from(bounds.size.height);
                    let mut shade = PathBuilder::fill();
                    if let Some((x, _)) = samples.first() {
                        shade.move_to(point(px(left + width * x), px(top)));
                    }
                    let mut path = editing.then(|| PathBuilder::stroke(px(1.25)));
                    for (index, (x, gain)) in samples.iter().copied().enumerate() {
                        let point = point(px(left + width * x), px(top + height * (1.0 - gain)));
                        if let Some(path) = path.as_mut() {
                            if index == 0 {
                                path.move_to(point);
                            } else {
                                path.line_to(point);
                            }
                        }
                        shade.line_to(point);
                    }
                    if let Some((x, _)) = samples.last() {
                        shade.line_to(point(px(left + width * x), px(top)));
                    }
                    shade.close();
                    if let Ok(shade) = shade.build() {
                        let ink = gpui::Hsla::from(rgba(theme::CLIP_FADE_SHADE))
                            .opacity(theme::clip_detail_opacity(clip_active));
                        window.paint_path(shade, ink);
                    }
                    if let Some(path) = path
                        && let Ok(path) = path.build()
                    {
                        window.paint_path(path, rgba(theme::CLIP_FADE_STROKE));
                    }
                },
            )
            .absolute()
            .inset_0(),
        )
        .absolute()
        .top(px(crate::editor::clip_name::CLIP_NAME_HEIGHT))
        .left_0()
        .right_0()
        .bottom_0()
}

pub(super) enum ClipPaintSource<'a> {
    Audio(&'a Clip),
    Midi(&'a MidiClip),
}

pub(in crate::editor) fn midi_trim_note_shapes(
    project: &hex_project::Project,
    clip: &MidiClip,
    trim: impl Into<crate::editor::trim::MidiEdgePreview>,
    visible_start: u64,
    visible_end: u64,
    merge_frames: u64,
) -> Vec<(f32, f32, crate::editor::midi_loop_notes::NoteRow)> {
    let trim = trim.into();
    let Ok(playback) = trim.source_playback(clip) else {
        return Vec::new();
    };
    let plans = clip.notes().iter().filter_map(|note| {
        let (start, duration) = trim.note_interval(note)?;
        playback.note_occurrences(start, duration).ok().map(|plan| {
            (
                plan,
                crate::editor::midi_loop_notes::NoteRow {
                    active: note.active(),
                    pitch: note.pitch(),
                },
            )
        })
    });
    crate::editor::midi_loop_notes::visible_occurrences(
        project.tempo_map(),
        trim.start(),
        plans,
        visible_start,
        visible_end,
        merge_frames,
        false,
    )
    .unwrap_or_default()
    .into_iter()
    .filter_map(|(start, end, pitch)| pitch.shape(start, end, visible_start, visible_end))
    .collect()
}

pub(in crate::editor) fn clip_grid_layer(
    theme: impl theme::ThemeSource,
    lines: &[crate::editor::musical_time::GridLine],
    start: u64,
    end: u64,
) -> Option<Div> {
    clip_grid_layer_impl(theme, lines, start, end, None)
}

/// Place the grid against the outer clip interval rather than its inset
/// content box. This shares the lane's physical-pixel columns.
pub(in crate::editor) fn aligned_clip_grid_layer(
    theme: impl theme::ThemeSource,
    lines: &[crate::editor::musical_time::GridLine],
    start: u64,
    end: u64,
    stroke: f32,
    has_border: bool,
) -> Option<Div> {
    clip_grid_layer_impl(theme, lines, start, end, Some(stroke)).map(|grid| {
        // The title content is transparent on a shared backdrop. Restrict
        // timeline strokes to the body instead of relying on an opaque title.
        grid.top(px(crate::editor::clip_name::CLIP_NAME_HEIGHT))
            .left(px(if has_border { -stroke } else { 0.0 }))
            .right_0()
    })
}

pub(super) fn clip_grid_layer_impl(
    theme: impl theme::ThemeSource,
    lines: &[crate::editor::musical_time::GridLine],
    start: u64,
    end: u64,
    stroke: Option<f32>,
) -> Option<Div> {
    if start >= end {
        return None;
    }
    let theme = theme.active_theme();
    let width = end - start;
    let children = lines
        .iter()
        .filter_map(|line| {
            let offset = line.frame.checked_sub(start)?;
            if offset == 0 || offset >= width {
                return None;
            }
            Some(
                div()
                    .debug_selector(|| format!("clip-grid-line-{}", line.frame))
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left(relative((offset as f64 / width as f64) as f32))
                    .w(px(stroke.unwrap_or(if line.meter_marker {
                        1.5
                    } else {
                        1.0
                    })))
                    .bg(rgb(if line.meter_marker {
                        theme::color_in(theme, theme::PaletteRole::Primary)
                    } else {
                        theme::clip_grid_line_color(theme)
                    }))
                    .opacity(theme::clip_grid_line_opacity(
                        line.emphasis,
                        line.meter_marker,
                    )),
            )
        })
        .collect::<Vec<_>>();
    (!children.is_empty()).then(|| {
        div()
            .debug_selector(|| "clip-musical-grid".to_owned())
            .absolute()
            .inset_0()
            .children(children)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn midi_trim_note_shapes_returns_empty_for_empty_clip() {
        let project = hex_project::Project::new(48_000).unwrap();
        let mut editor = hex_project::Editor::new(project, 4).unwrap();
        let hex_project::Created::Track(track) = editor
            .execute(hex_project::Command::from(
                hex_project::MidiCommand::AddMidiTrack {
                    name: "midi".into(),
                },
            ))
            .unwrap()
        else {
            panic!("track");
        };
        let hex_project::Created::Clip(clip_id) = editor
            .execute(hex_project::Command::from(
                hex_project::MidiCommand::PlaceMidiClip {
                    track,
                    start: BeatTime::from_quarters(0).unwrap(),
                    length: BeatTime::from_quarters(4).unwrap(),
                },
            ))
            .unwrap()
        else {
            panic!("clip");
        };
        let clip = editor.project().midi_clip(clip_id).unwrap();
        let trim = clip
            .preview_edge_trim(
                hex_project::TrimEdge::Right,
                BeatTime::from_quarters(4).unwrap(),
            )
            .unwrap();
        assert!(midi_trim_note_shapes(editor.project(), clip, trim, 0, 100, 1).is_empty());
    }
}
