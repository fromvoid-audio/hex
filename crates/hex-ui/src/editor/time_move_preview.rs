//! Passive time-chunk fragments retain their timeline bounds and clip shell.
//! Passive titles and contours share the canonical clip paint owner. Compact
//! rows skip body construction; other rows use cached waveform/note summaries.
//! Inputs remain prepared display data, never edits.
use super::tracks::aligned_clip_grid_layer;
use super::viewport::Viewport;
use crate::theme;
use gpui::{Div, div, prelude::*, px, rgb};
use hex_project::Clip;

mod intervals;
pub(super) use intervals::time_fragments_outside;

pub(super) fn move_exclusions(
    display: Option<&super::time_selection::TimeRangeMoveDisplay<'_>>,
    track: hex_project::TrackId,
    track_index: usize,
) -> [Option<(u64, u64)>; 2] {
    let Some(display) = display else {
        return [None, None];
    };
    let source = (!display.copy_modifier && display.source.tracks().contains(&track))
        .then_some((display.source.start(), display.source.end()));
    let destination = (track_index >= display.destination_first_index
        && track_index <= display.destination_last_index)
        .then_some((display.destination_start, display.destination_end));
    [source, destination]
}

pub(super) fn clip_intersects_exclusions(clip: &Clip, exclusions: [Option<(u64, u64)>; 2]) -> bool {
    let Some(end) = clip.start().checked_add(clip.duration()) else {
        return false;
    };
    exclusions
        .into_iter()
        .flatten()
        .any(|(start, stop)| start < end && stop > clip.start())
}

pub(super) fn clip_fragments_outside(
    clip: &Clip,
    exclusions: [Option<(u64, u64)>; 2],
    tempo: &hex_project::TempoMap,
) -> [Option<Clip>; 3] {
    let Some(clip_end) = clip.start().checked_add(clip.duration()) else {
        return [None, None, None];
    };
    let intervals = time_fragments_outside(clip.start(), clip_end, exclusions);
    let mut result = [None, None, None];
    for (index, interval) in intervals.into_iter().enumerate() {
        if let Some((start, end)) = interval {
            result[index] =
                hex_project::preview_clip_fragment_with_tempo(clip, start, end, start, tempo).ok();
        }
    }
    result
}

pub(super) fn clip_intersection(clip: &Clip, interval: (u64, u64)) -> Option<(u64, u64)> {
    let end = clip.start().checked_add(clip.duration())?;
    let start = clip.start().max(interval.0);
    let stop = end.min(interval.1);
    (start < stop).then_some((start, stop))
}

#[derive(Clone, Copy)]
pub(super) struct PassiveFragmentLane<'a> {
    pub lane_width: f32,
    pub scale: f32,
    pub fill: u32,
    pub viewport: Viewport,
    pub viewport_end: u64,
    pub grid: &'a [super::musical_time::GridLine],
    pub header_only: bool,
}

pub(super) struct PassiveMidiClip<'a> {
    pub clip_id: hex_project::ClipId,
    pub name: &'a str,
    pub active: bool,
    pub source_interval: (u64, u64),
    pub timeline_interval: (u64, u64),
}

pub(super) fn passive_audio_fragment(
    lane: PassiveFragmentLane<'_>,
    clip: &Clip,
    waveform: Option<&std::sync::Arc<hex_session::CachedWaveform>>,
    cache: std::rc::Rc<super::waveform_geometry::WaveformViewCache>,
    selector: String,
    theme: impl theme::ThemeSource,
) -> Option<Div> {
    let active_theme = theme.active_theme();
    let PassiveFragmentLane {
        lane_width,
        scale,
        fill,
        viewport,
        viewport_end,
        grid,
        header_only,
    } = lane;
    let end = clip.start().checked_add(clip.duration())?;
    let start = clip.start().max(viewport.start);
    let stop = end.min(viewport_end);
    if start >= stop || viewport.length == 0 {
        return None;
    }
    let left = (start - viewport.start) as f64 / viewport.length as f64;
    let width = (stop - start) as f64 / viewport.length as f64;
    let pixel_width = super::trim::rendered_clip_width(lane_width, width);
    let has_border = hex_widgets::rectangle_border_width(pixel_width) > 0.0;
    let stroke = 1.0 / scale.max(1.0);
    let color =
        theme::clip_activity_outline(active_theme, clip.active(), theme::PaletteRole::ClipOutline);
    let detail_opacity = theme::clip_detail_opacity(clip.active());
    let header_selector = format!("{selector}-name");
    let mut content = hex_widgets::rectangle_surface(left as f32, width as f32, pixel_width)
        .left_0()
        .w_full()
        .border_l(px(if has_border { stroke } else { 0.0 }))
        .border_r(px(0.0))
        .debug_selector(move || selector.clone())
        .border_color(rgb(color))
        .bg(rgb(fill))
        .when(has_border, |surface| {
            surface
                .bg(gpui::transparent_black())
                .border_color(gpui::transparent_black())
        });
    if !header_only {
        content = content.children(
            aligned_clip_grid_layer(active_theme, grid, start, stop, stroke, has_border)
                .map(|grid| grid.opacity(detail_opacity)),
        );
        let body = if let Some(waveform) = waveform {
            super::waveform::waveform_view_cached(
                waveform,
                clip,
                start..stop,
                None,
                cache,
                theme::waveform_ink_for_fill(fill),
            )
        } else {
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .px_1()
                .text_xs()
                .text_color(rgb(theme::color_in(
                    active_theme,
                    theme::PaletteRole::Muted,
                )))
                .child(theme::text("missing media"))
        };
        content = content.child(super::tracks::clip_waveform_body(body));
    }
    content = content.child(
        super::clip_name::passive_name_header(
            active_theme,
            clip.name(),
            fill,
            clip.active(),
            has_border,
        )
        .debug_selector(move || header_selector.clone()),
    );
    Some(if has_border {
        super::clip_boundary::backdrop_shell(
            content,
            left as f32,
            width as f32,
            super::clip_boundary::Backdrop {
                body: fill,
                header: fill,
                outline: color,
                hover_outline: color,
                stroke,
                header_height: super::clip_name::CLIP_NAME_HEIGHT,
                header_gradient: None,
                notch: super::clip_boundary::Notch::new(stop == end),
            },
            true,
            || "passive-audio-trailing".into(),
        )
    } else {
        super::clip_boundary::clip_boundary_shell(
            content,
            super::clip_boundary::BoundaryShell {
                left: left as f32,
                width: width as f32,
                stroke,
                color,
                hover: color,
                visible: true,
                native_leading: false,
                bottom_inset: 0.0,
            },
            || "passive-audio-trailing".into(),
        )
    })
}

/// A passive MIDI fragment showing canonical `source_interval` frames at
/// `timeline_interval`. `notes(start, end, merge_frames)` returns the shapes
/// and row fit of the canonical source frames `[start, end)` that land in the
/// visible part of this fragment, so every visible repeat stays inside it.
pub(super) fn passive_midi_fragment(
    lane: PassiveFragmentLane<'_>,
    clip: PassiveMidiClip<'_>,
    notes: impl FnOnce(
        u64,
        u64,
        u64,
    ) -> (
        Vec<(f32, f32, crate::editor::midi_loop_notes::NoteRow)>,
        super::midi_thumbnail::PitchFit,
    ),
    selector: String,
    theme: impl theme::ThemeSource,
) -> Option<Div> {
    let active_theme = theme.active_theme();
    let PassiveFragmentLane {
        lane_width,
        scale,
        fill,
        viewport,
        viewport_end,
        grid,
        header_only,
    } = lane;
    let PassiveMidiClip {
        clip_id,
        name,
        active,
        source_interval,
        timeline_interval,
    } = clip;
    let visible_start = timeline_interval.0.max(viewport.start);
    let visible_end = timeline_interval.1.min(viewport_end);
    if visible_start >= visible_end || viewport.length == 0 {
        return None;
    }
    let left = (visible_start - viewport.start) as f64 / viewport.length as f64;
    let width = (visible_end - visible_start) as f64 / viewport.length as f64;
    let pixel_width = super::trim::rendered_clip_width(lane_width, width);
    let has_border = hex_widgets::rectangle_border_width(pixel_width) > 0.0;
    let stroke = 1.0 / scale.max(1.0);
    let color = theme::clip_activity_outline(active_theme, active, theme::PaletteRole::ClipOutline);
    let detail_opacity = theme::clip_detail_opacity(active);
    let notes_selector = format!("{selector}-notes-{}", clip_id.value());
    let header_selector = format!("{selector}-name-{}", clip_id.value());
    let mut content = hex_widgets::rectangle_surface(left as f32, width as f32, pixel_width)
        .left_0()
        .w_full()
        .border_l(px(if has_border { stroke } else { 0.0 }))
        .border_r(px(0.0))
        .debug_selector(move || format!("{selector}-{}", clip_id.value()))
        .bg(rgb(fill))
        .border_color(rgb(color))
        .when(has_border, |surface| {
            surface
                .bg(gpui::transparent_black())
                .border_color(gpui::transparent_black())
        });
    if !header_only {
        content = content.children(
            aligned_clip_grid_layer(
                active_theme,
                grid,
                visible_start,
                visible_end,
                stroke,
                has_border,
            )
            .map(|grid| grid.opacity(detail_opacity)),
        );
        // The visible destination maps frame-for-frame onto canonical source
        // frames; shapes are fractions of that window, so they land unchanged.
        let source_start = source_interval
            .0
            .checked_add(visible_start - timeline_interval.0);
        let source_end = source_start
            .and_then(|start| start.checked_add(visible_end - visible_start))
            .map(|end| end.min(source_interval.1));
        if let (Some(start), Some(end)) = (source_start, source_end)
            && start < end
        {
            let (shapes, fit) = notes(
                start,
                end,
                super::midi_loop_notes::merge_frames(end - start, pixel_width, scale),
            );
            let note_ink =
                crate::editor::midi_loop_notes::NoteInks::new(active_theme, fill, active);
            let (notes, _) = super::tracks::midi_note_canvas(
                move || notes_selector.clone(),
                shapes,
                fit,
                note_ink,
            );
            content = content.child(super::tracks::clip_waveform_body(notes));
        }
    }
    content = content.child(
        super::clip_name::passive_name_header(active_theme, name, fill, active, has_border)
            .debug_selector(move || header_selector.clone()),
    );
    Some(if has_border {
        super::clip_boundary::backdrop_shell(
            content,
            left as f32,
            width as f32,
            super::clip_boundary::Backdrop {
                body: fill,
                header: fill,
                outline: color,
                hover_outline: color,
                stroke,
                header_height: super::clip_name::CLIP_NAME_HEIGHT,
                header_gradient: None,
                notch: super::clip_boundary::Notch::new(visible_end == timeline_interval.1),
            },
            true,
            || "passive-midi-trailing".into(),
        )
    } else {
        super::clip_boundary::clip_boundary_shell(
            content,
            super::clip_boundary::BoundaryShell {
                left: left as f32,
                width: width as f32,
                stroke,
                color,
                hover: color,
                visible: true,
                native_leading: false,
                bottom_inset: 0.0,
            },
            || "passive-midi-trailing".into(),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use hex_project::{ClipCommand, ClipFade, Command, Created, Editor, Project, TimeRange};

    #[test]
    fn a_range_dragged_into_a_fade_previews_the_same_cropped_fades_as_the_drop() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        let Created::Imported { track, clip, .. } = editor
            .execute(Command::from(ClipCommand::ImportAudioTrack {
                name: "fade".into(),
                path: "fade.wav".into(),
                sample_rate: 48_000,
                frames: 96_000,
            }))
            .unwrap()
        else {
            panic!("import")
        };
        let fade = ClipFade::new(96_000, 0, 0, 60_000)
            .unwrap()
            .with_curve_laws([ClipFade::DEFAULT_S_CURVE; 2]);
        editor
            .execute(Command::from(ClipCommand::SetClipFadeEnvelope {
                clip,
                fade,
            }))
            .unwrap();
        let before = editor.project().clone();
        let source = (0, 12_000);
        let destination = (60_000, 72_000);
        let preview = clip_fragments_outside(
            before.clip(clip).unwrap(),
            [Some(source), Some(destination)],
            before.tempo_map(),
        );
        editor
            .execute(Command::from(ClipCommand::MoveTimeRange {
                range: TimeRange::new(vec![track], source.0, source.1).unwrap(),
                track,
                frame: destination.0,
            }))
            .unwrap();
        let shown: Vec<_> = preview
            .iter()
            .flatten()
            .map(|part| (part.start(), part.duration(), part.fade()))
            .collect();
        let mut dropped: Vec<_> = editor
            .project()
            .track(track)
            .unwrap()
            .clips()
            .iter()
            .filter(|part| part.start() != destination.0)
            .map(|part| (part.start(), part.duration(), part.fade()))
            .collect();
        dropped.sort_unstable_by_key(|part| part.0);
        assert_eq!(shown, dropped);
        assert_eq!(shown.len(), 2);
        assert!(
            shown
                .iter()
                .all(|(_, _, fade)| fade.out_floor() > 0 || fade.in_floor() > 0)
        );
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
mod visual_tests {
    use super::*;
    use crate::editor::clip_drag_ui_test::audio_project;
    use gpui::{Context, Render, TestAppContext, VisualTestContext, Window};
    use std::{cell::Cell, rc::Rc};

    struct Fragments {
        audio: Clip,
        midi: hex_project::ClipId,
        name: String,
        compact: bool,
        cropped: bool,
        mapped: Rc<Cell<Option<(u64, u64)>>>,
    }
    impl Render for Fragments {
        fn render(
            &mut self,
            window: &mut Window,
            cx: &mut Context<Self>,
        ) -> impl gpui::IntoElement {
            let length = if self.cropped { 48_000 } else { 192_000 };
            let viewport = Viewport { start: 0, length };
            let scale = window.scale_factor();
            let mapped = Rc::clone(&self.mapped);
            div()
                .flex()
                .flex_col()
                .w(px(300.0))
                .h(px(88.0))
                .child(
                    div()
                        .relative()
                        .w(px(300.0))
                        .h(px(44.0))
                        .children(passive_audio_fragment(
                            PassiveFragmentLane {
                                lane_width: 300.0,
                                scale,
                                fill: 0x856050,
                                viewport,
                                viewport_end: length,
                                grid: &[],
                                header_only: self.compact,
                            },
                            &self.audio,
                            None,
                            Rc::new(Default::default()),
                            "fragment-audio".into(),
                            &*cx,
                        )),
                )
                .child(
                    div()
                        .relative()
                        .w(px(300.0))
                        .h(px(44.0))
                        .children(passive_midi_fragment(
                            PassiveFragmentLane {
                                lane_width: 300.0,
                                scale,
                                fill: 0x856050,
                                viewport,
                                viewport_end: length,
                                grid: &[],
                                header_only: self.compact,
                            },
                            PassiveMidiClip {
                                clip_id: self.midi,
                                name: &self.name,
                                active: true,
                                source_interval: (0, 96_000),
                                timeline_interval: (0, 96_000),
                            },
                            move |start, end, _| {
                                mapped.set(Some((start, end)));
                                (
                                    vec![(
                                        0.0,
                                        0.5,
                                        crate::editor::midi_loop_notes::NoteRow {
                                            active: true,
                                            pitch: 60,
                                        },
                                    )],
                                    super::super::midi_thumbnail::PitchFit::from_pitches([60]),
                                )
                            },
                            "fragment-midi".into(),
                            &*cx,
                        )),
                )
        }
    }
    #[gpui::test]
    fn fragment_titles_cuts_crops_and_compact_body_preserve_source_mapping(
        cx: &mut TestAppContext,
    ) {
        use hex_project::{BeatTime, Command, Created, Editor};
        let (project, _, track, audio) = audio_project();
        let mut canonical = Editor::new(project, 16).unwrap();
        let Created::Clip(midi) = canonical
            .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
                track,
                start: BeatTime::ZERO,
                length: BeatTime::from_quarters(4).unwrap(),
            }))
            .unwrap()
        else {
            panic!("midi clip")
        };
        let audio = canonical.project().clip(audio).unwrap().clone();
        let name = canonical
            .project()
            .midi_clip(midi)
            .unwrap()
            .name()
            .to_owned();
        for compact in [false, true] {
            for cropped in [false, true] {
                let mapped = Rc::new(Cell::new(None));
                let oracle = Fragments {
                    audio: audio.clone(),
                    midi,
                    name: name.clone(),
                    compact,
                    cropped,
                    mapped: Rc::clone(&mapped),
                };
                let handle = *cx.add_window(move |_, _| oracle);
                let mut visual = VisualTestContext::from_window(handle, cx);
                visual.run_until_parked();
                let midi_root =
                    Box::leak(format!("fragment-midi-{}", midi.value()).into_boxed_str());
                let midi_name =
                    Box::leak(format!("fragment-midi-name-{}", midi.value()).into_boxed_str());
                let scale = visual.update(|window, _| window.scale_factor());
                for (root, header, tail) in [
                    (
                        "fragment-audio",
                        "fragment-audio-name",
                        "passive-audio-trailing",
                    ),
                    (midi_root, midi_name, "passive-midi-trailing"),
                ] {
                    let bounds = visual.debug_bounds(root).unwrap();
                    let title = visual.debug_bounds(header).unwrap();
                    assert_eq!(
                        title.size.height,
                        px(super::super::clip_name::CLIP_NAME_HEIGHT)
                    );
                    if cropped {
                        let corner = gpui::point(bounds.right() - px(0.25), bounds.top() + px(2.0))
                            .scale(scale);
                        assert!(
                            visual
                                .rendered_quad_paint_layers(root, false)
                                .iter()
                                .any(|(_, mask)| mask.contains(&corner)),
                            "viewport crop remains square and filled"
                        );
                    } else {
                        super::super::clip_boundary::tests::assert_open_upper_right(
                            &mut visual,
                            root,
                            tail,
                            Some(header),
                        );
                    }
                }
                assert_eq!(
                    mapped.get(),
                    (!compact).then_some((0, if cropped { 48_000 } else { 96_000 }))
                );
                let notes =
                    Box::leak(format!("fragment-midi-notes-{}", midi.value()).into_boxed_str());
                if compact {
                    assert!(visual.debug_bounds(notes).is_none());
                } else {
                    let notes = visual.debug_bounds(notes).unwrap();
                    assert!(
                        notes.top() >= visual.debug_bounds(midi_name).unwrap().bottom(),
                        "notes remain in the body below the title"
                    );
                }
            }
        }
    }
}
