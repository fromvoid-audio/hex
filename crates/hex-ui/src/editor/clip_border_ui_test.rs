//! Border assertions read completed GPUI scene quads, including retained scenes.
use crate::editor::{
    EditorView,
    clip_drag_ui_test::{audio_project, editor_window},
    viewport::Viewport,
};
use crate::theme;
use gpui::{Modifiers, MouseButton, TestAppContext, VisualTestContext};
use hex_project::{BeatTime, ClipId, Command, Created, Editor};
use std::sync::Arc;
/// Real scene probe shared by preview consumers; source/input tests own the gesture.
pub(in crate::editor) fn assert_open_upper_right(
    visual: &mut VisualTestContext,
    selector: &'static str,
    trailing: &'static str,
    title: Option<&'static str>,
) {
    let bounds = visual
        .debug_bounds(selector)
        .expect("actual preview surface");
    assert!(bounds.size.width > gpui::px(2.0) && bounds.size.height > gpui::px(2.0));
    let scale = visual.update(|window, _| window.scale_factor());
    let cut = 5.0_f32
        .min(f32::from(bounds.size.width) / 2.0)
        .min(f32::from(bounds.size.height) / 2.0);
    let corner = gpui::point(
        bounds.right() - gpui::px(0.25),
        bounds.top() + gpui::px(cut * 0.5),
    )
    .scale(scale);
    // Match the surface/header's own completed quads, not an underlying clip
    // that the transparent cut is correctly allowed to reveal.
    for paint_selector in std::iter::once(selector).chain(title) {
        let layers = visual.rendered_quad_paint_layers(paint_selector, false);
        assert!(!layers.is_empty(), "actual completed surface/header paint");
        assert!(
            layers.iter().all(|(_, mask)| !mask.contains(&corner)),
            "preview fill and title must leave the actual cut open"
        );
    }
    let edge = visual
        .debug_bounds(trailing)
        .expect("physical trailing column");
    assert_eq!(edge.left(), bounds.right());
    assert_eq!(f64::from(edge.scale(scale).size.width), 1.0);
    let layers = visual.rendered_quad_paint_layers(trailing, false);
    assert!(!layers.is_empty());
    assert!(
        layers
            .iter()
            .all(|(_, mask)| mask.top() >= (bounds.top() + gpui::px(cut)).scale(scale)),
        "edge must begin below the cut"
    );
}

#[gpui::test]
fn notched_header_fills_its_clipped_corner_with_the_authored_mask(cx: &mut TestAppContext) {
    use gpui::{Bounds, Context, Render, Window, canvas, div, point, prelude::*, px, rgb, size};

    const HEADER: u32 = 0x856050;
    const CASES: [(&str, f32, f32); 2] = [("wide-notch", 42.5, 12.5), ("short-notch", 7.0, 39.0)];
    struct ClipCorners;
    impl Render for ClipCorners {
        fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl gpui::IntoElement {
            let stroke = 1.0 / window.scale_factor();
            let mut lane = div().relative().w(px(120.0)).h(px(80.0));
            for (selector, width, top) in CASES {
                let left = 18.5;
                let cut = 5.0_f32.min(width / 2.0);
                let notch = super::Notch::new(true);
                let style = super::Backdrop {
                    body: 0x553320,
                    header: HEADER,
                    outline: 0x222222,
                    hover_outline: 0x222222,
                    stroke,
                    header_height: 14.0,
                    header_gradient: None,
                    notch: notch.clone(),
                    muted_hatch: false,
                };
                lane = lane
                    .child(
                        canvas(
                            move |bounds, _, _| notch.observe(bounds),
                            move |bounds, _, window, cx| {
                                super::paint_backdrop(
                                    bounds,
                                    &style,
                                    rgb(style.outline).into(),
                                    window,
                                    cx,
                                );
                            },
                        )
                        .absolute()
                        .left(px(left))
                        .top(px(top))
                        .w(px(width))
                        .h(px(20.0)),
                    )
                    .child(
                        div()
                            .absolute()
                            .left(px(left + width - cut - stroke))
                            .top(px(top))
                            .size(px(cut + stroke))
                            .debug_selector(move || selector.into()),
                    );
            }
            lane
        }
    }

    let handle = *cx.add_window(|_, _| ClipCorners);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let scale = visual.update(|window, _| window.scale_factor());
    for (selector, width, top) in CASES {
        let mask = Bounds::new(point(px(18.5), px(top)), size(px(width), px(20.0))).scale(scale);
        let triangles = visual
            .rendered_path_triangles(selector)
            .into_iter()
            .filter(|triangle| triangle.color == rgb(HEADER).into())
            .collect::<Vec<_>>();
        assert_eq!(triangles.len(), 3);
        assert!(triangles.iter().all(|triangle| triangle.mask == mask));
        let area = triangles
            .iter()
            .map(|triangle| {
                let [a, b, c] = triangle.vertices;
                (f64::from(b.x - a.x) * f64::from(c.y - a.y)
                    - f64::from(b.y - a.y) * f64::from(c.x - a.x))
                .abs()
                    / 2.0
            })
            .sum::<f64>();
        let cut = f64::from(5.0_f32.min(width / 2.0));
        let scale = f64::from(scale);
        let joined_edge = cut + 1.0 / scale;
        assert_eq!(
            area,
            (joined_edge * joined_edge - cut * cut / 2.0) * scale * scale
        );
    }
}

#[gpui::test]
fn pixel_ghosts_keep_authored_endpoints_on_shared_physical_columns(cx: &mut TestAppContext) {
    use gpui::{Context, Div, Render, Window, div, prelude::*, px};
    struct Ghosts;
    impl Render for Ghosts {
        fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl gpui::IntoElement {
            let stroke = 1.0 / window.scale_factor().max(1.0);
            let mut root = div().relative().w(px(240.0)).h(px(80.0));
            for (name, tail, left, width, native) in [
                ("pixel-narrow", "pixel-narrow-tail", 13.25, 0.75, false),
                ("pixel-normal", "pixel-normal-tail", 96.75, 80.0, true),
                (
                    "pixel-fractional",
                    "pixel-fractional-tail",
                    183.25,
                    43.75,
                    true,
                ),
            ] {
                let body: Div = hex_widgets::rectangle_surface_pixels(left, 20.25, width, 32.0)
                    .debug_selector(move || name.into())
                    .left_0()
                    .top_0()
                    .w_full()
                    .h_full()
                    .border_l(px(if native { stroke } else { 0.0 }))
                    .border_r(px(0.0))
                    .bg(gpui::rgb(0x856050));
                root = root.child(super::pixel_backdrop_shell(
                    body,
                    gpui::Bounds::new(
                        gpui::point(px(left), px(20.25)),
                        gpui::size(px(width), px(32.0)),
                    ),
                    super::Backdrop {
                        body: 0x856050,
                        header: 0x856050,
                        outline: 0x222222,
                        hover_outline: 0x222222,
                        stroke,
                        header_height: 14.0,
                        header_gradient: None,
                        notch: super::Notch::new(native),
                        muted_hatch: false,
                    },
                    native,
                    move || tail.into(),
                ));
            }
            root
        }
    }
    let handle = *cx.add_window(|_, _| Ghosts);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let scale = visual.update(|window, _| window.scale_factor());
    for (name, tail, left, width) in [
        ("pixel-narrow", "pixel-narrow-tail", 13.25, 0.75),
        ("pixel-normal", "pixel-normal-tail", 96.75, 80.0),
        ("pixel-fractional", "pixel-fractional-tail", 183.25, 43.75),
    ] {
        let bounds = visual.debug_bounds(name).unwrap();
        assert!((f32::from(bounds.left()) - left).abs() <= 0.5);
        assert!((f32::from(bounds.size.width) - width).abs() <= 0.5);
        assert!((f32::from(bounds.top()) - 20.25).abs() <= 0.5);
        assert_eq!(bounds.size.height, px(32.0));
        let edge = visual.debug_bounds(tail).unwrap();
        assert_eq!(
            edge.left(),
            bounds.right(),
            "edge shares the projected endpoint, not a rounded nested offset"
        );
        assert_eq!(f64::from(edge.scale(scale).size.width), 1.0);
    }
    assert_open_upper_right(&mut visual, "pixel-normal", "pixel-normal-tail", None);
    assert_open_upper_right(
        &mut visual,
        "pixel-fractional",
        "pixel-fractional-tail",
        None,
    );
}

fn click(visual: &mut VisualTestContext, clip: ClipId, modifiers: Modifiers) {
    let selector = Box::leak(format!("clip-name-{}", clip.value()).into_boxed_str());
    let bounds = visual.debug_bounds(selector).unwrap();
    visual.simulate_mouse_down(bounds.center(), MouseButton::Left, modifiers);
    visual.simulate_mouse_up(bounds.center(), MouseButton::Left, modifiers);
    visual.run_until_parked();
}

#[gpui::test]
fn narrow_audio_and_midi_clips_paint_as_joined_color_bars(cx: &mut TestAppContext) {
    use hex_project::{ClipFlavor, ElementColor};
    cx.update(crate::editor::bind_editor_keys);
    let (project, track, _, imported) = audio_project();
    let asset = project.clip(imported).unwrap().asset();
    let mut canonical = Editor::new(project, 32).unwrap();
    canonical
        .execute(Command::from(hex_project::ClipCommand::RemoveClip(
            imported,
        )))
        .unwrap();
    canonical
        .execute(Command::from(hex_project::TrackCommand::SetTrackColor {
            track,
            color: ElementColor::Red,
        }))
        .unwrap();
    let mut clips = Vec::new();
    for i in 0..17 {
        let frame = 24_000 + if i == 16 { 10_000 } else { i * 200 };
        let command = if i < 8 {
            Command::from(hex_project::ClipCommand::PlaceClip {
                track,
                asset,
                start: frame,
                duration: 200,
                source_offset: 0,
                source_length: 200,
                looping: false,
            })
        } else {
            let tempo = canonical.project().tempo_map();
            let start = tempo.frame_to_beat(frame).unwrap();
            let duration = if i == 16 { 32 } else { 200 };
            let end = tempo.frame_to_beat(frame + duration).unwrap();
            Command::from(hex_project::MidiCommand::PlaceMidiClip {
                track,
                start,
                length: BeatTime::from_raw(end.raw() - start.raw()),
            })
        };
        let Created::Clip(clip) = canonical.execute(command).unwrap() else {
            panic!("clip");
        };
        if i == 15 {
            let tempo = canonical.project().tempo_map();
            let start = tempo.frame_to_beat(frame).unwrap();
            let end = tempo.frame_to_beat(frame + 190).unwrap();
            canonical
                .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
                    clip,
                    start: BeatTime::ZERO,
                    duration: BeatTime::from_raw(end.raw() - start.raw()),
                    pitch: 60,
                    channel: 0,
                    velocity: 100,
                }))
                .unwrap();
        }
        canonical
            .execute(Command::from(hex_project::ClipCommand::SetClipFlavor {
                clip,
                flavor: if i == 16 {
                    ClipFlavor::Accent
                } else {
                    ClipFlavor::Muted
                },
            }))
            .unwrap();
        clips.push(clip);
    }
    let media = std::collections::BTreeMap::from([(
        asset,
        hex_engine::Audio::new(48_000, vec![[0.0; 2]; 96_000]).unwrap(),
    )]);
    let project = canonical.project().clone();
    let (_, preview) = hex_engine::compile::project_with_midi_preview(&project, &media).unwrap();
    let (handle, editor) = editor_window(cx, project, Arc::new(preview));
    let mut visual = VisualTestContext::from_window(handle, cx);
    let set_view = |visual: &mut VisualTestContext, start, length| {
        editor.update(visual, |view, cx| {
            view.viewport = Some(Viewport { start, length });
            view.timeline_nav.snap_grid = crate::editor::musical_time::SnapGrid::Off;
            cx.notify();
        });
        visual.run_until_parked();
    };
    set_view(&mut visual, 0, 144_000);
    let bars = Box::leak(format!("narrow-clip-bars-{}", track.value()).into_boxed_str());
    let muted = theme::clip_fill(&visual, ElementColor::Red, ClipFlavor::Muted, false);
    let accent = theme::clip_fill(&visual, ElementColor::Red, ClipFlavor::Accent, false);
    let fills = visual.rendered_filled_quads(bars);
    let one_fill = |color| {
        let mut matches = fills
            .iter()
            .filter(|(_, fill)| *fill == gpui::rgb(color).into());
        let bounds = matches.next().expect("colored bar").0;
        assert!(
            matches.next().is_none(),
            "touching clips share one paint bar"
        );
        bounds
    };
    let muted_bar = one_fill(muted);
    let accent_bar = one_fill(accent);
    assert!(muted_bar.size.width > accent_bar.size.width);
    assert!(
        muted_bar.right() < accent_bar.left(),
        "keep the gap visible"
    );
    let first = clips[0];
    let midi = clips[15];
    let audio_visual = Box::leak(format!("clip-visual-{}", first.value()).into_boxed_str());
    let midi_visual = Box::leak(format!("midi-clip-visual-{}", midi.value()).into_boxed_str());
    let audio_edge = Box::leak(format!("clip-trailing-{}", first.value()).into_boxed_str());
    let midi_edge = Box::leak(format!("midi-clip-trailing-{}", midi.value()).into_boxed_str());
    assert!(visual.debug_bounds(audio_edge).is_none());
    assert!(visual.debug_bounds(midi_edge).is_none());
    let first_bounds = visual.debug_bounds(audio_visual).unwrap();
    let midi_bounds = visual.debug_bounds(midi_visual).unwrap();
    assert!(first_bounds.right() < midi_bounds.left());
    click(&mut visual, first, Modifiers::default());
    assert_eq!(
        editor.read_with(&visual, |view, _| view.selected_clip()),
        Some(first)
    );
    assert_eq!(visual.debug_bounds(audio_visual), Some(first_bounds));
    let selected = theme::arrangement_clip_body_fill(muted, true);
    assert!(
        visual
            .rendered_filled_quads(bars)
            .iter()
            .any(|(_, fill)| { *fill == gpui::rgb(selected).into() })
    );

    let lane_width = editor.read_with(&visual, |view, _| {
        view.timeline_caches.drag_lanes[&track].width
    });
    let notes = Box::leak(format!("clip-notes-{}", midi.value()).into_boxed_str());
    for width in [5.0, 8.0, 14.0, 36.0] {
        let length = (200.0 * lane_width / width).round() as u64;
        set_view(&mut visual, 24_000, length);
        assert!(visual.debug_bounds(audio_edge).is_some());
        assert!(visual.debug_bounds(midi_edge).is_some());
        let bounds = visual.debug_bounds(audio_visual).unwrap();
        assert!((f32::from(bounds.size.width) - width).abs() < 1.0);
        assert!(
            visual.debug_bounds("clip-waveform-body").is_some(),
            "audio clip waveform body must remain visible at width {width}"
        );
        assert!(
            visual.debug_bounds(notes).is_some(),
            "midi clip notes must remain visible at width {width}"
        );
        assert_eq!(
            editor.read_with(&visual, |view, _| view.selected_clip()),
            Some(first)
        );
    }
    assert!(visual.debug_bounds(bars).is_none());

    let length = (200.0 * lane_width / 36.0).round() as u64;
    let clip_width = |visual: &mut VisualTestContext, selector| {
        f32::from(visual.debug_bounds(selector).unwrap().size.width)
    };
    set_view(&mut visual, 24_044 - length, length);
    assert!((clip_width(&mut visual, audio_visual) - 8.0).abs() < 1.0);
    assert!(visual.debug_bounds("clip-waveform-body").is_some());
    set_view(&mut visual, 27_156, length);
    assert!((clip_width(&mut visual, midi_visual) - 8.0).abs() < 1.0);
    assert!(visual.debug_bounds(notes).is_some());
}

#[gpui::test]
fn selected_audio_midi_borders_cover_visible_bounds_and_restore_each_member(
    cx: &mut TestAppContext,
) {
    cx.update(crate::editor::bind_editor_keys);
    let (project, track, _, imported) = audio_project();
    let asset = project.clip(imported).unwrap().asset();
    let mut canonical = Editor::new(project, 16).unwrap();
    canonical
        .execute(Command::from(hex_project::ClipCommand::RemoveClip(
            imported,
        )))
        .unwrap();
    let mut clips = Vec::new();
    for i in 0..5 {
        let command = if i % 2 == 0 {
            Command::from(hex_project::ClipCommand::PlaceClip {
                track,
                asset,
                start: i * 36_000,
                duration: 24_000,
                source_offset: 0,
                source_length: 24_000,
                looping: false,
            })
        } else {
            Command::from(hex_project::MidiCommand::PlaceMidiClip {
                track,
                start: canonical
                    .project()
                    .tempo_map()
                    .frame_to_beat(i * 36_000)
                    .unwrap(),
                length: BeatTime::ONE,
            })
        };
        let Created::Clip(id) = canonical.execute(command).unwrap() else {
            panic!("clip")
        };
        clips.push((
            id,
            if i % 2 == 0 {
                "clip-visual"
            } else {
                "midi-clip-visual"
            },
        ));
    }
    let original = canonical.project().clone();
    let media = std::collections::BTreeMap::from([(
        asset,
        hex_engine::Audio::new(48_000, vec![[0.0; 2]; 96_000]).unwrap(),
    )]);
    let (_, preview) = hex_engine::compile::project_with_midi_preview(&original, &media)
        .expect("real prepared mixed-clip preview");
    let (handle, editor) = editor_window(cx, original.clone(), Arc::new(preview));
    let mut visual = VisualTestContext::from_window(handle, cx);
    editor.update(&mut visual, |view, cx| {
        view.viewport = Some(Viewport {
            start: 18_000,
            length: 144_000,
        });
        view.timeline_nav.snap_grid = crate::editor::musical_time::SnapGrid::Off;
        cx.notify();
    });
    visual.run_until_parked();
    // Inject after the editor loads its stored theme; a non-black role
    // proves every unselected outline reads the palette.
    let _outline = visual.update(|_, cx| theme::inject_test_clip_outline_in(cx, 0x2a4b6c));
    editor.update(&mut visual, |_, cx| cx.notify());
    visual.run_until_parked();
    let selectors = clips
        .iter()
        .map(|(id, prefix)| {
            Box::leak(format!("{prefix}-{}", id.value()).into_boxed_str()) as &'static str
        })
        .collect::<Vec<_>>();
    let bounds = selectors
        .iter()
        .map(|s| visual.debug_bounds(s).unwrap())
        .collect::<Vec<_>>();
    let lane = visual
        .debug_bounds(Box::leak(
            format!("arrangement-lane-{}", track.value()).into_boxed_str(),
        ))
        .unwrap();
    assert_eq!(
        bounds[0].left(),
        lane.left(),
        "left clipped clip starts at viewport"
    );
    // The outer row reserves its right divider; frame projection uses the
    // independently captured inner timeline width.
    let timeline = editor.read_with(&visual, |view, _| view.timeline_caches.drag_lanes[&track]);
    assert!(
        (f32::from(bounds[4].right()) - (timeline.left + timeline.width)).abs() < 0.1,
        "right clipped clip ends at viewport"
    );
    click(&mut visual, clips[0].0, Modifiers::default());
    click(
        &mut visual,
        clips[4].0,
        Modifiers {
            shift: true,
            ..Modifiers::default()
        },
    );
    let primary = editor.read_with(&visual, |view, _| view.selected_clip);
    for toggled in [false, true] {
        if toggled {
            click(
                &mut visual,
                clips[2].0,
                Modifiers {
                    platform: true,
                    ..Modifiers::default()
                },
            );
            // Inspect deselection away from hover; unselected hover keeps its
            // existing separate affordance. The first pass also covers a
            // selected clip under the pointer.
            visual.simulate_mouse_move(
                gpui::point(lane.right() - gpui::px(4.0), lane.bottom() - gpui::px(4.0)),
                None,
                Modifiers::default(),
            );
            visual.run_until_parked();
        }
        for (index, ((id, _), selector)) in clips.iter().zip(&selectors).enumerate() {
            let selected = !(toggled && index == 2);
            let (color, widths, mask) = visual
                .rendered_border(selector)
                .expect("actual painted border");
            assert_eq!(
                color,
                gpui::Hsla::from(gpui::rgb(if selected {
                    theme::color_in(&visual, theme::PaletteRole::Primary)
                } else {
                    theme::color_in(&visual, theme::PaletteRole::ClipOutline)
                })),
                "{id:?} selected border"
            );
            let zero = gpui::ScaledPixels::default();
            assert!(
                widths.top > zero
                    && widths.bottom > zero
                    && widths.left > zero
                    && widths.right == zero
            );
            let current = visual.debug_bounds(selector).unwrap();
            assert_eq!(
                current, bounds[index],
                "selection does not change clip geometry"
            );
            assert!(mask.size.width > zero && mask.size.height > zero);
            let edge_prefix = if clips[index].1 == "midi-clip-visual" {
                "midi-clip"
            } else {
                "clip"
            };
            let edge_name = Box::leak(
                format!(
                    "{edge_prefix}-{}trailing-{}",
                    if selected { "selected-" } else { "" },
                    id.value()
                )
                .into_boxed_str(),
            );
            let trailing = visual.debug_bounds(edge_name).unwrap();
            assert_eq!(trailing.left(), current.right());
            let scale = visual.update(|window, _| window.scale_factor());
            assert_eq!(f64::from(trailing.scale(scale).size.width), 1.0);
            if index != 4 {
                let expected = (current.top() + gpui::px(5.0)).scale(scale);
                let layers = visual.rendered_quad_paint_layers(edge_name, false);
                assert!(!layers.is_empty());
                assert!(
                    layers.iter().all(|(_, mask)| mask.top() >= expected),
                    "raised edge must leave the corner open"
                );
                let body_color = visual.rendered_background(selector).unwrap();
                let corner = gpui::point(
                    current.right() - gpui::px(0.25),
                    current.top() + gpui::px(0.25),
                )
                .scale(scale);
                assert!(
                    visual
                        .rendered_filled_quads(selector)
                        .iter()
                        .filter(|(_, fill)| *fill == body_color)
                        .all(|(bounds, _)| !bounds.contains(&corner)),
                    "the cut must be transparent, not a covering triangle"
                );
            }
            let fill = editor.read_with(&visual, |view: &EditorView, cx| {
                let source = view.state.as_ref().unwrap().project.track(track).unwrap();
                let flavor = source
                    .clips()
                    .iter()
                    .find(|c| c.id() == *id)
                    .map(|c| c.flavor())
                    .unwrap_or_else(|| {
                        source
                            .midi_clips()
                            .iter()
                            .find(|c| c.id() == *id)
                            .unwrap()
                            .flavor()
                    });
                theme::arrangement_clip_body_fill(
                    theme::clip_fill(cx, source.color(), flavor, false),
                    selected,
                )
            });
            assert_eq!(
                visual.rendered_background(selector),
                Some(gpui::rgb(fill).into())
            );
        }
    }
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.selected_clip, primary, "membership-only invalidation");
        assert_eq!(view.state.as_ref().unwrap().project.as_ref(), &original);
        assert!(view.test_probes.last_enqueued_edit.is_none());
    });
    // The selected border also follows the real held edge preview, and escape
    // restores the original visible geometry without submitting a model edit.
    let audio = clips[2].0;
    click(&mut visual, audio, Modifiers::default());
    let edge = visual
        .debug_bounds(Box::leak(
            format!("clip-trim-right-{}", audio.value()).into_boxed_str(),
        ))
        .unwrap()
        .center();
    let moved = gpui::point(edge.x - gpui::px(8.0), edge.y);
    visual.simulate_mouse_down(edge, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(moved, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    assert_eq!(
        visual
            .rendered_border("trim-live-preview")
            .expect("held edge preview")
            .0,
        gpui::Hsla::from(gpui::rgb(theme::color_in(
            &visual,
            theme::PaletteRole::Primary
        )))
    );
    let trim = visual.debug_bounds("trim-live-preview").unwrap();
    let trailing = visual.debug_bounds("trim-preview-trailing").unwrap();
    let scale = visual.update(|window, _| window.scale_factor());
    assert_eq!(trailing.left(), trim.right());
    assert_eq!(f64::from(trailing.scale(scale).size.width), 1.0);
    visual.simulate_keystrokes("escape");
    visual.simulate_mouse_up(moved, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    assert!(visual.debug_bounds("trim-live-preview").is_none());
    assert_eq!(visual.debug_bounds(selectors[2]), Some(bounds[2]));
    editor.read_with(&visual, |view, _| {
        assert!(view.interaction.active_trim_drag.is_none());
        assert_eq!(view.state.as_ref().unwrap().project.as_ref(), &original);
        assert!(view.test_probes.last_enqueued_edit.is_none());
    });
}

type BorderFixture = (
    crate::editor::external_audio_drop_ui_test::BatchFiles,
    gpui::AnyWindowHandle,
    gpui::Entity<EditorView>,
    hex_project::TrackId,
    Vec<(ClipId, &'static str)>,
);

/// Private bounded startup: no ambient browser/catalog or shared fixture changes.
fn bottom_border_fixture(cx: &mut TestAppContext) -> BorderFixture {
    use gpui::AppContext;
    use hex_session::service::{Event, Request, Service};
    fn next(service: &Service) -> Event {
        let until = crate::test_wait::hang_deadline();
        loop {
            if let Ok(event) = service.try_event() {
                assert!(event.error.is_none(), "{:?}", event.error);
                return event;
            }
            assert!(
                std::time::Instant::now() < until,
                "next: hang guard expired"
            );
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }
    cx.update(crate::editor::bind_editor_keys);
    let files = crate::editor::external_audio_drop_ui_test::BatchFiles::new();
    let wav = files.wav("border.wav", 48_000, 96_000);
    let directory = wav.parent().unwrap();
    std::fs::create_dir(directory.join("samples")).unwrap();
    let service = Service::new(48_000, 16, 8_000_000).unwrap();
    next(&service);
    service.submit(Request::Import(wav.clone())).unwrap();
    let event = next(&service);
    let source = &event.state.project.tracks()[0];
    let track = source.id();
    let asset = source.clips()[0].asset();
    service
        .submit(Request::Edit(Command::from(
            hex_project::ClipCommand::RemoveClip(source.clips()[0].id()),
        )))
        .unwrap();
    let mut event = next(&service);
    let mut clips = Vec::new();
    for i in 0..5 {
        let command = if i % 2 == 0 {
            Command::from(hex_project::ClipCommand::PlaceClip {
                track,
                asset,
                start: i * 36_000,
                duration: 24_000,
                source_offset: 0,
                source_length: 24_000,
                looping: false,
            })
        } else {
            Command::from(hex_project::MidiCommand::PlaceMidiClip {
                track,
                start: BeatTime::from_raw(i * 3 * (1 << 31)),
                length: BeatTime::ONE,
            })
        };
        service.submit(Request::Edit(command)).unwrap();
        event = next(&service);
        let Created::Clip(id) = event.created.unwrap() else {
            panic!("clip");
        };
        clips.push((
            id,
            if i % 2 == 0 {
                "clip-visual"
            } else {
                "midi-clip-visual"
            },
        ));
    }
    let handle = *cx.add_window(|_, _| gpui::Empty);
    let editor = cx
        .update_window(handle, |_, window, cx| {
            let editor = window.replace_root(cx, |window, cx| {
                EditorView::new_for_test_with_browser_directory(window, cx, service, directory)
            });
            editor.update(cx, |v, cx| {
                assert_eq!(v.browser.directory, directory.join("samples"));
                assert_eq!(v.browser.places, vec![directory.join("samples")]);
                v.state = Some(event.state);
                v.viewport = Some(Viewport {
                    start: 18_000,
                    length: 144_000,
                });
                v.focus.focus(window);
                cx.notify();
            });
            editor
        })
        .unwrap();
    (files, handle, editor, track, clips)
}

#[gpui::test]
fn all_four_clip_edges_paint_above_actual_row_separator_without_geometry_changes(
    cx: &mut TestAppContext,
) {
    let (_files, handle, editor, track, clips) = bottom_border_fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.update(|window, _| window.activate_window());
    visual.run_until_parked();
    // Inject after the editor loads its stored theme; a non-black role
    // proves every unselected outline reads the palette.
    let _outline = visual.update(|_, cx| theme::inject_test_clip_outline_in(cx, 0x2a4b6c));
    editor.update(&mut visual, |_, cx| cx.notify());
    visual.run_until_parked();
    let original = editor.read_with(&visual, |v, _| v.state.as_ref().unwrap().project.snapshot());
    let lane_selector = Box::leak(format!("arrangement-lane-{}", track.value()).into_boxed_str());
    let separator_selector =
        Box::leak(format!("lane-separator-{}", track.value()).into_boxed_str());
    for target_height in [44.0, 88.0, 22.0] {
        let current_height = f32::from(visual.debug_bounds(lane_selector).unwrap().size.height);
        if current_height != target_height {
            let selector =
                Box::leak(format!("track-height-resize-{}", track.value()).into_boxed_str());
            let down = visual.debug_bounds(selector).unwrap().center();
            let up = gpui::point(down.x, down.y + gpui::px(target_height - current_height));
            visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
            visual.simulate_mouse_move(up, MouseButton::Left, Modifiers::default());
            visual.simulate_mouse_up(up, MouseButton::Left, Modifiers::default());
            visual.run_until_parked();
        }
        let lane = visual.debug_bounds(lane_selector).unwrap();
        assert!((f32::from(lane.size.height) - target_height).abs() < 0.1);
        let selectors = clips
            .iter()
            .map(|(id, prefix)| {
                Box::leak(format!("{prefix}-{}", id.value()).into_boxed_str()) as &'static str
            })
            .collect::<Vec<_>>();
        let bounds = selectors
            .iter()
            .map(|s| visual.debug_bounds(s).unwrap())
            .collect::<Vec<_>>();
        click(&mut visual, clips[0].0, Modifiers::default());
        click(
            &mut visual,
            clips[4].0,
            Modifiers {
                shift: true,
                ..Modifiers::default()
            },
        );
        for deselect in [false, true] {
            if deselect {
                click(
                    &mut visual,
                    clips[2].0,
                    Modifiers {
                        platform: true,
                        ..Modifiers::default()
                    },
                );
            }
            visual.simulate_mouse_move(
                gpui::point(lane.right() - gpui::px(3.0), lane.bottom() + gpui::px(3.0)),
                None,
                Modifiers::default(),
            );
            visual.run_until_parked();
            let separator = visual.debug_bounds(separator_selector).unwrap();
            let separator_layers = visual.rendered_quad_paint_layers(separator_selector, false);
            assert!(!separator_layers.is_empty());
            let scale = visual.update(|window, _| window.scale_factor());
            for (i, selector) in selectors.iter().enumerate() {
                let current = visual.debug_bounds(selector).unwrap();
                assert_eq!(
                    current, bounds[i],
                    "selection leaves geometry/input bounds intact"
                );
                let (color, widths, mask) = visual.rendered_border(selector).unwrap();
                let selected = !(deselect && i == 2);
                assert_eq!(
                    color,
                    gpui::rgb(if selected {
                        theme::color_in(&visual, theme::PaletteRole::Primary)
                    } else {
                        theme::color_in(&visual, theme::PaletteRole::ClipOutline)
                    })
                    .into()
                );
                let zero = gpui::ScaledPixels::default();
                assert!(
                    widths.top > zero
                        && widths.bottom > zero
                        && widths.left > zero
                        && widths.right == zero
                );
                let scaled = current.scale(scale);
                let layers = visual.rendered_quad_paint_layers(selector, true);
                assert!(!layers.is_empty());
                // Retained rendering may replay one border as several masked
                // fragments. Check every pixel-center strip, not just the last
                // matching fragment's mask.
                let edges = [
                    (
                        scaled.left(),
                        scaled.top(),
                        scaled.right() - gpui::px(if i == 4 { 0.0 } else { 5.0 }).scale(scale),
                        scaled.top() + widths.top,
                    ),
                    (
                        scaled.left(),
                        scaled.bottom() - widths.bottom,
                        scaled.right(),
                        scaled.bottom(),
                    ),
                    (
                        scaled.left(),
                        scaled.top(),
                        scaled.left() + widths.left,
                        scaled.bottom(),
                    ),
                ];
                let prefix = if clips[i].1 == "midi-clip-visual" {
                    "midi-clip"
                } else {
                    "clip"
                };
                let edge_name = Box::leak(
                    format!(
                        "{prefix}-{}trailing-{}",
                        if selected { "selected-" } else { "" },
                        clips[i].0.value()
                    )
                    .into_boxed_str(),
                );
                let trailing = visual.debug_bounds(edge_name).unwrap();
                assert_eq!(trailing.left(), current.right());
                assert_eq!(f64::from(trailing.scale(scale).size.width), 1.0);
                if trailing.left() < lane.right() {
                    let trailing_layers = visual.rendered_quad_paint_layers(edge_name, false);
                    assert!(
                        !trailing_layers.is_empty(),
                        "visible trailing edge must paint"
                    );
                    let edge_order = trailing_layers
                        .iter()
                        .map(|(order, _)| *order)
                        .max()
                        .unwrap();
                    let separator_order = separator_layers
                        .iter()
                        .map(|(order, _)| *order)
                        .max()
                        .unwrap();
                    assert!(
                        edge_order > separator_order,
                        "trailing edge must paint above the row separator"
                    );
                }
                for (edge, (left, top, right, bottom)) in edges.iter().enumerate() {
                    let x0 = f64::from(*left);
                    let x1 = f64::from(*right);
                    let y0 = f64::from(*top);
                    let y1 = f64::from(*bottom);
                    for x in (x0.floor() as i32)..(x1.ceil() as i32) {
                        for y in (y0.floor() as i32)..(y1.ceil() as i32) {
                            let x = x as f64 + 0.5;
                            let y = y as f64 + 0.5;
                            if x < x0 || x >= x1 || y < y0 || y >= y1 {
                                continue;
                            }
                            let contains = |mask: &gpui::Bounds<gpui::ScaledPixels>| {
                                x >= f64::from(mask.left())
                                    && x < f64::from(mask.right())
                                    && y >= f64::from(mask.top())
                                    && y < f64::from(mask.bottom())
                            };
                            let order = layers.iter().filter(|(_, mask)| contains(mask))
                                .map(|(order, _)| *order).max()
                                .unwrap_or_else(|| panic!("missing edge {edge} at {x},{y}: bounds={scaled:?} last_mask={mask:?} layers={layers:?}"));
                            let sep = separator.scale(scale);
                            if x >= f64::from(sep.left())
                                && x < f64::from(sep.right())
                                && y >= f64::from(sep.top())
                                && y < f64::from(sep.bottom())
                            {
                                for (separator_order, mask) in &separator_layers {
                                    if contains(mask) {
                                        assert!(
                                            order > *separator_order,
                                            "row separator covers edge {edge} at {x},{y}: clip={order:?} separator={separator_order:?}"
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
                eprintln!(
                    "four edges clip={} height={} selected={selected} fragments={} separator_fragments={}",
                    clips[i].0.value(),
                    f32::from(lane.size.height),
                    layers.len(),
                    separator_layers.len()
                );
            }
            assert_eq!(
                bounds[0].left(),
                lane.left(),
                "left clipped selection edge visible"
            );
            let timeline = editor.read_with(&visual, |v, _| v.timeline_caches.drag_lanes[&track]);
            assert!(
                (f32::from(bounds[4].right()) - (timeline.left + timeline.width)).abs() < 0.1,
                "right clipped selection edge visible"
            );
        }
    }
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.state.as_ref().unwrap().project.snapshot(), original);
        assert!(v.test_probes.last_enqueued_edit.is_none());
    });
}

#[gpui::test]
fn selected_track_header_has_no_selection_outline_and_color_strip_stays_distinct(
    cx: &mut TestAppContext,
) {
    let (_files, handle, editor) = crate::editor::clip_drag_ui_test::upper_rail_owned_fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let tracks = editor.read_with(&visual, |view, _| {
        view.state
            .as_ref()
            .unwrap()
            .project
            .tracks()
            .iter()
            .map(|t| (t.id(), t.color()))
            .collect::<Vec<_>>()
    });
    let before = editor.read_with(&visual, |view, _| {
        view.state.as_ref().unwrap().project.snapshot()
    });
    for (id, color) in tracks.clone() {
        let header = Box::leak(format!("arrangement-track-header-{}", id.value()).into_boxed_str());
        let name = Box::leak(format!("track-name-{}", id.value()).into_boxed_str());
        let bounds = visual.debug_bounds(header).unwrap();
        let target = visual.debug_bounds(name).unwrap().center();
        visual.simulate_click(target, Modifiers::default());
        visual.run_until_parked();
        let outline = Box::leak(format!("track-selection-outline-{}", id.value()).into_boxed_str());
        assert!(visual.debug_bounds(outline).is_none());
        assert_eq!(
            visual.debug_bounds(header).unwrap(),
            bounds,
            "selection must not shift controls"
        );
        let strip = Box::leak(format!("track-color-strip-{}", id.value()).into_boxed_str());
        assert!(visual.debug_bounds(strip).is_none());
        let plate = Box::leak(format!("track-name-plate-{}", id.value()).into_boxed_str());
        assert_eq!(
            visual.debug_bounds(plate).unwrap().left(),
            bounds.left() + gpui::px(1.)
        );
        assert_eq!(
            visual.rendered_background(plate).unwrap(),
            gpui::rgb(theme::element_colors(&visual, color).selected_track).into()
        );
        editor.read_with(&visual, |view, _| {
            assert_eq!(view.selected_track, Some(id));
            assert_eq!(view.state.as_ref().unwrap().project.snapshot(), before);
        });
    }
    editor.update(&mut visual, |view, cx| {
        view.mode = crate::editor::EditorMode::Session;
        cx.notify();
    });
    visual.run_until_parked();
    for (id, color) in tracks {
        let strip = Box::leak(format!("session-track-color-strip-{}", id.value()).into_boxed_str());
        assert_eq!(
            visual.debug_bounds(strip).unwrap().size.height,
            gpui::px(4.)
        );
        assert_eq!(
            visual.rendered_background(strip).unwrap(),
            gpui::rgb(theme::element_colors(&visual, color).accent).into()
        );
    }
}

fn assert_clip_header_fill(visual: &mut VisualTestContext, prefix: &str, id: ClipId) {
    let parent = Box::leak(format!("{prefix}-{}", id.value()).into_boxed_str());
    let header = Box::leak(format!("clip-name-{}", id.value()).into_boxed_str());
    let bounds = visual.debug_bounds(parent).unwrap();
    let fill = visual.debug_bounds(header).unwrap();
    let (_, mask) = visual.rendered_surface_geometry(header).unwrap();
    let scale = visual.update(|window, _| window.scale_factor());
    let physical = fill.scale(scale);
    let outer = bounds.scale(scale);
    let clip = |value: gpui::ScaledPixels| f64::from(value);
    let visible_left = clip(physical.left()).max(clip(mask.left()));
    let visible_right = clip(physical.right()).min(clip(mask.right()));
    let visible_top = clip(physical.top()).max(clip(mask.top()));
    let visible_bottom = clip(physical.bottom()).min(clip(mask.bottom()));
    let (_, widths, _) = visual.rendered_border(parent).unwrap();
    assert!(visible_left >= clip(outer.left()) + clip(widths.left));
    assert!(visible_right <= clip(outer.right()) - clip(widths.right));
    assert!(visible_top >= clip(outer.top()) + clip(widths.top));
    assert!(visible_bottom <= clip(outer.bottom()) - clip(widths.bottom));
}

#[gpui::test]
fn arrangement_grid_extends_ruler_lines_with_bar_beat_subdivision_hierarchy(
    cx: &mut TestAppContext,
) {
    let (project, track, _, _) = audio_project();
    let mut canonical = Editor::new(project, 16).unwrap();
    canonical
        .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
            track,
            start: BeatTime::from_quarters(128).unwrap(),
            length: BeatTime::ONE,
        }))
        .unwrap();
    let (handle, editor) = editor_window(cx, canonical.project().clone(), Arc::default());
    let mut visual = VisualTestContext::from_window(handle, cx);
    // 1. Sub-bar zoom (2 bars at 48kHz / 120 BPM): bars > ruler beats > subdivisions.
    editor.update(&mut visual, |v, cx| {
        v.viewport = Some(Viewport {
            start: 0,
            length: 192_000,
        });
        v.timeline_nav.snap_grid = crate::editor::musical_time::SnapGrid::Adaptive;
        cx.notify();
    });
    visual.run_until_parked();
    let scale = visual.update(|window, _| window.scale_factor());
    let grid_width = f32::from(visual.debug_bounds("arrangement-grid").unwrap().size.width);
    let (bar_frame, ruler_beat_frame, minor_frame) = editor.read_with(&visual, |v, _| {
        let state = v.state.as_ref().unwrap();
        let viewport = Viewport {
            start: 0,
            length: 192_000,
        };
        let ticks = crate::editor::musical_time::ruler_ticks(&state.project, viewport, grid_width);
        let lines = crate::editor::musical_time::grid_lines(
            &state.project,
            viewport,
            grid_width,
            v.timeline_nav.snap_grid,
        );
        let bar = lines
            .iter()
            .find(|line| line.frame > 0 && line.bar_start)
            .expect("visible bar line")
            .frame;
        let ruler_beat = ticks
            .iter()
            .find(|tick| tick.frame > 0 && !tick.bar_start)
            .expect("visible non-bar ruler tick")
            .frame;
        let minor = lines
            .iter()
            .find(|line| {
                line.frame > 0
                    && !line.bar_start
                    && ticks.iter().all(|tick| tick.frame != line.frame)
            })
            .expect("visible subdivision line")
            .frame;
        (bar, ruler_beat, minor)
    });
    let width_of = |visual: &mut VisualTestContext, frame: u64| {
        let selector: &'static str =
            Box::leak(format!("arrangement-grid-line-{frame}").into_boxed_str());
        f64::from(
            visual
                .debug_bounds(selector)
                .unwrap()
                .scale(scale)
                .size
                .width,
        )
    };
    let bar_w = width_of(&mut visual, bar_frame);
    let beat_w = width_of(&mut visual, ruler_beat_frame);
    let minor_w = width_of(&mut visual, minor_frame);
    assert!(
        bar_w > beat_w && beat_w > minor_w,
        "expected bar ({bar_w}) > ruler beat ({beat_w}) > subdivision ({minor_w}) at scale {scale}"
    );
    // 2. Multi-bar zoom (~36 px/bar): grid shows every bar while ruler marks every 2nd bar,
    // so ruler bar lines extend thicker than intermediate bar lines.
    visual.simulate_resize(gpui::size(gpui::px(800.0), gpui::px(600.0)));
    editor.update(&mut visual, |v, cx| {
        v.viewport = Some(Viewport {
            start: 0,
            length: 96_000 * 16,
        });
        cx.notify();
    });
    visual.run_until_parked();
    let grid_width = f32::from(visual.debug_bounds("arrangement-grid").unwrap().size.width);
    let lines = editor.read_with(&visual, |v, _| {
        let state = v.state.as_ref().unwrap();
        let viewport = v.visible_viewport(state.timeline_frames);
        crate::editor::musical_time::grid_lines(
            &state.project,
            viewport,
            grid_width,
            v.timeline_nav.snap_grid,
        )
    });
    let ruler_bar = lines
        .iter()
        .find(|line| {
            line.frame > 0
                && line.bar_start
                && visual
                    .debug_bounds(Box::leak(
                        format!("ruler-tick-{}", line.frame).into_boxed_str(),
                    ))
                    .is_some()
        })
        .expect("visible rendered ruler bar")
        .frame;
    let inner_bar = lines
        .iter()
        .find(|line| {
            line.frame > 0
                && line.bar_start
                && visual
                    .debug_bounds(Box::leak(
                        format!("ruler-tick-{}", line.frame).into_boxed_str(),
                    ))
                    .is_none()
        })
        .expect("visible intermediate bar without a ruler tick")
        .frame;
    assert!(
        width_of(&mut visual, ruler_bar) > width_of(&mut visual, inner_bar),
        "ruler bar tick ({ruler_bar}) must extend thicker than intermediate bar ({inner_bar})"
    );
}

#[gpui::test]
fn clip_name_fill_stays_inside_clip_border(cx: &mut TestAppContext) {
    let (project, _track, _, clip) = audio_project();
    let (handle, _editor) = editor_window(cx, project, Arc::default());
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    assert_clip_header_fill(&mut visual, "clip-visual", clip);
}

#[gpui::test]
fn adjacent_clip_edges_share_one_grid_pixel(cx: &mut TestAppContext) {
    let (project, track, _, first) = audio_project();
    let mut canonical = Editor::new(project, 16).unwrap();
    let Created::Clip(second) = canonical
        .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
            track,
            start: BeatTime::from_quarters(4).unwrap(),
            length: BeatTime::ONE,
        }))
        .unwrap()
    else {
        panic!("midi clip")
    };
    let asset = canonical.project().clip(first).unwrap().asset();
    let media = std::collections::BTreeMap::from([(
        asset,
        hex_engine::Audio::new(48_000, vec![[0.0; 2]; 96_000]).unwrap(),
    )]);
    let (_, preview) =
        hex_engine::compile::project_with_midi_preview(canonical.project(), &media).unwrap();
    let (handle, editor) = editor_window(cx, canonical.project().clone(), Arc::new(preview));
    let mut visual = VisualTestContext::from_window(handle, cx);
    let trailing = Box::leak(format!("clip-trailing-{}", first.value()).into_boxed_str());
    let following = Box::leak(format!("midi-clip-visual-{}", second.value()).into_boxed_str());
    for start in [0, 337] {
        editor.update(&mut visual, |v, cx| {
            v.viewport = Some(Viewport {
                start,
                length: 192_000,
            });
            cx.notify();
        });
        visual.run_until_parked();
        let scale = visual.update(|window, _| window.scale_factor());
        let edge = visual.debug_bounds(trailing).unwrap().scale(scale);
        let next = visual.debug_bounds(following).unwrap().scale(scale);
        let grid = visual
            .debug_bounds("arrangement-grid-line-96000")
            .unwrap()
            .scale(scale);
        let inner_grid = visual
            .debug_bounds("clip-grid-line-48000")
            .unwrap()
            .scale(scale);
        let lane_grid = visual
            .debug_bounds("arrangement-grid-line-48000")
            .unwrap()
            .scale(scale);
        let (_, border, _) = visual.rendered_border(following).unwrap();
        assert_eq!(f64::from(edge.size.width), 1.0);
        assert_eq!(
            f64::from(grid.size.width),
            if scale >= 2.0 { 3.0 } else { 2.0 }
        );
        assert_eq!(f64::from(border.left), 1.0);
        assert_eq!(edge.left(), grid.left());
        assert_eq!(edge.left(), next.left());
        assert_eq!(
            inner_grid.left(),
            lane_grid.left(),
            "internal clip grid must share the lane column"
        );
        assert_clip_header_fill(&mut visual, "clip-visual", first);
        assert_clip_header_fill(&mut visual, "midi-clip-visual", second);
    }
    click(&mut visual, first, Modifiers::default());
    assert_clip_header_fill(&mut visual, "clip-visual", first);
    assert_clip_header_fill(&mut visual, "midi-clip-visual", second);
    let selected_edge =
        Box::leak(format!("clip-selected-trailing-{}", first.value()).into_boxed_str());
    let selected = visual.debug_bounds(selected_edge).unwrap();
    let grid = visual.debug_bounds("arrangement-grid-line-96000").unwrap();
    assert_eq!(selected.left(), grid.left());
    assert_eq!(
        visual.rendered_background(selected_edge),
        Some(gpui::Background::from(gpui::rgb(theme::color_in(
            &visual,
            theme::PaletteRole::Primary
        ))))
    );
    let selected_order = visual
        .rendered_quad_paint_layers(selected_edge, false)
        .iter()
        .map(|(order, _)| *order)
        .max()
        .unwrap();
    let next_order = visual
        .rendered_quad_paint_layers(following, true)
        .iter()
        .map(|(order, _)| *order)
        .max()
        .unwrap();
    assert!(
        selected_order > next_order,
        "selected seam remains visible above an unselected neighbor"
    );
}

#[gpui::test]
fn resolved_clip_canvas_can_paint_a_distinct_edge_in_the_parent_scene(cx: &mut TestAppContext) {
    use gpui::{
        Context, Render, Window, canvas, div, fill, point, prelude::*, px, relative, rgb, size,
    };
    use std::{cell::Cell, rc::Rc};
    struct Fixture(Rc<Cell<usize>>, Rc<Cell<usize>>);
    impl Render for Fixture {
        fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl gpui::IntoElement {
            let stroke = 1.0 / window.scale_factor();
            let clicks = self.0.clone();
            let lane_clicks = self.1.clone();
            div()
                .relative()
                .w(px(240.0))
                .h(px(80.0))
                .debug_selector(|| "edge-oracle-lane".into())
                .on_mouse_down(MouseButton::Left, move |_, _, _| {
                    lane_clicks.set(lane_clicks.get() + 1)
                })
                .child(
                    div()
                        .absolute()
                        .left(px(13.25))
                        .top(px(10.25))
                        .w(px(43.75))
                        .h(px(32.0))
                        .debug_selector(|| "edge-oracle-body".into())
                        .group("edge-oracle")
                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                            clicks.set(clicks.get() + 1);
                            cx.stop_propagation();
                        })
                        .child(
                            div()
                                .absolute()
                                .left(relative(1.0))
                                .top_0()
                                .bottom_0()
                                .w(px(stroke))
                                .debug_selector(|| "edge-oracle-nested-layout".into()),
                        )
                        .child(
                            div()
                                .absolute()
                                .inset_0()
                                .text_color(rgb(0xf003a7))
                                .group_hover("edge-oracle", |style| style.text_color(rgb(0x03f0a7)))
                                .child(
                                    canvas(
                                        |_, _, _| (),
                                        move |bounds, _, window, _| {
                                            let color = window.text_style().color;
                                            window.paint_quad(fill(
                                                gpui::Bounds::new(
                                                    point(bounds.right(), bounds.top()),
                                                    size(px(stroke), bounds.size.height),
                                                ),
                                                color,
                                            ));
                                        },
                                    )
                                    .absolute()
                                    .inset_0(),
                                ),
                        ),
                )
        }
    }
    let clicks = Rc::new(Cell::new(0));
    let lane_clicks = Rc::new(Cell::new(0));
    let handle = *cx.add_window(|_, _| Fixture(clicks.clone(), lane_clicks.clone()));
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let body = visual.debug_bounds("edge-oracle-body").unwrap();
    let scale = visual.update(|window, _| window.scale_factor());
    assert_eq!(scale, 2.0, "GPUI's test platform uses a fixed 2× scale");
    let nested = visual.debug_bounds("edge-oracle-nested-layout").unwrap();
    assert_ne!(
        nested.left(),
        body.right(),
        "reproduce nested layout rounding"
    );
    let edge = visual
        .rendered_filled_quads("edge-oracle-lane")
        .into_iter()
        .filter(|(_, color)| *color == gpui::Background::from(rgb(0xf003a7)))
        .collect::<Vec<_>>();
    assert_eq!(edge.len(), 1, "distinct edge paint inside lane");
    assert_eq!(edge[0].0.left(), body.right().scale(scale));
    assert_eq!(f64::from(edge[0].0.size.width), 1.0);
    visual.simulate_mouse_move(body.center(), None, Modifiers::default());
    visual.run_until_parked();
    assert!(
        visual
            .rendered_filled_quads("edge-oracle-lane")
            .iter()
            .any(|(bounds, color)| bounds.left() == body.right().scale(scale)
                && *color == gpui::Background::from(rgb(0x03f0a7)))
    );
    visual.simulate_click(body.center(), Modifiers::default());
    assert_eq!(clicks.get(), 1, "the body still receives its pointer input");
    visual.simulate_click(
        point(body.right() + px(0.25), body.center().y),
        Modifiers::default(),
    );
    assert_eq!(
        lane_clicks.get(),
        1,
        "the painted edge does not intercept input"
    );
    assert_eq!(clicks.get(), 1);
}

#[gpui::test]
fn resolved_edge_scene_witness_distinguishes_occlusion_order(cx: &mut TestAppContext) {
    use gpui::{
        Bounds, Context, Pixels, Render, Window, canvas, div, fill, point, prelude::*, px, rgb,
        size,
    };
    use std::{cell::Cell, rc::Rc};
    struct Fixture {
        witness: Rc<Cell<Option<Bounds<Pixels>>>>,
        edge_above: Rc<Cell<bool>>,
        clipped: Rc<Cell<bool>>,
        selected: Rc<Cell<bool>>,
    }
    impl Render for Fixture {
        fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl gpui::IntoElement {
            let stroke = 1.0 / window.scale_factor();
            let clipped = self.clipped.get();
            let color = if self.selected.get() {
                0xf003a7
            } else {
                0x03a7f0
            };
            let separator = || {
                div()
                    .absolute()
                    .left(px(56.0))
                    .top(px(10.25))
                    .w(px(4.0))
                    .h(px(32.0))
                    .bg(rgb(0x334455))
                    .debug_selector(|| "edge-witness-separator".into())
            };
            let body = div()
                .absolute()
                .left(px(13.25))
                .top(px(10.25))
                .w(px(43.75))
                .h(px(32.0))
                .debug_selector(|| "edge-witness-body".into())
                .child(
                    canvas(
                        |_, _, _| (),
                        move |bounds, _, window, _| {
                            let edge = Bounds::new(
                                point(bounds.right(), bounds.top()),
                                size(px(stroke), bounds.size.height),
                            );
                            let mask = clipped.then(|| gpui::ContentMask {
                                bounds: Bounds::from_corners(
                                    point(edge.left(), bounds.center().y),
                                    edge.bottom_right(),
                                ),
                            });
                            window.with_content_mask(mask, |window| {
                                window.paint_quad(fill(edge, rgb(color)));
                            });
                        },
                    )
                    .absolute()
                    .inset_0(),
                );
            let mut lane = div()
                .relative()
                .w(px(240.0))
                .h(px(80.0))
                .debug_selector(|| "edge-witness-lane".into());
            if self.edge_above.get() {
                lane = lane.children([separator()]);
            }
            lane = lane.child(body);
            if !self.edge_above.get() {
                lane = lane.children([separator()]);
            }
            if let Some(bounds) = self.witness.get() {
                lane = lane.child(
                    div()
                        .absolute()
                        .left(bounds.left())
                        .top(bounds.top())
                        .w(bounds.size.width)
                        .h(bounds.size.height)
                        .debug_selector(|| "edge-witness".into()),
                );
            }
            lane
        }
    }
    let witness = Rc::new(Cell::new(None));
    let edge_above = Rc::new(Cell::new(false));
    let clipped = Rc::new(Cell::new(false));
    let selected = Rc::new(Cell::new(false));
    let handle = *cx.add_window(|_, _| Fixture {
        witness: witness.clone(),
        edge_above: edge_above.clone(),
        clipped: clipped.clone(),
        selected: selected.clone(),
    });
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let lane = visual.debug_bounds("edge-witness-lane").unwrap();
    let body = visual.debug_bounds("edge-witness-body").unwrap();
    let scale = visual.update(|window, _| window.scale_factor());
    witness.set(Some(Bounds::new(
        point(body.right() - lane.left(), body.top() - lane.top()),
        size(px(1.0 / scale), body.size.height),
    )));
    let check = |visual: &mut VisualTestContext, above: bool| {
        visual.update(|window, _| window.refresh());
        visual.run_until_parked();
        let edge = visual.rendered_quad_paint_layers("edge-witness", false);
        let separator = visual.rendered_quad_paint_layers("edge-witness-separator", false);
        assert_eq!(
            edge.len(),
            1,
            "witness identifies the exact painted edge quad"
        );
        assert_eq!(separator.len(), 1);
        assert_eq!(edge[0].0 > separator[0].0, above, "detect occlusion order");
    };
    check(&mut visual, false);
    assert!(
        visual
            .rendered_filled_quads("edge-witness-lane")
            .iter()
            .any(|(bounds, color)| bounds.left() == body.right().scale(scale)
                && *color == gpui::Background::from(rgb(0x03a7f0)))
    );
    edge_above.set(true);
    selected.set(true);
    check(&mut visual, true);
    let unmasked = visual.rendered_quad_paint_layers("edge-witness", false);
    assert!(unmasked[0].1.top() < body.center().y.scale(scale));
    assert!(
        visual
            .rendered_filled_quads("edge-witness-lane")
            .iter()
            .any(|(bounds, color)| bounds.left() == body.right().scale(scale)
                && *color == gpui::Background::from(rgb(0xf003a7)))
    );
    clipped.set(true);
    visual.update(|window, _| window.refresh());
    visual.run_until_parked();
    let edge = visual.rendered_quad_paint_layers("edge-witness", false);
    assert_eq!(edge.len(), 1);
    assert_eq!(
        edge[0].1.top(),
        body.center().y.scale(scale),
        "detect the actual clip mask"
    );
}

#[gpui::test]
fn resolved_backdrop_edge_follows_hover_without_capturing_input(cx: &mut TestAppContext) {
    use gpui::{Context, Render, Window, div, prelude::*, px, rgb};
    use std::{cell::Cell, rc::Rc};
    struct Fixture(Rc<Cell<usize>>);
    impl Render for Fixture {
        fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl gpui::IntoElement {
            let clicks = self.0.clone();
            let body = div()
                .absolute()
                .inset_0()
                .debug_selector(|| "resolved-hover-body".into())
                .on_mouse_down(MouseButton::Left, move |_, _, _| {
                    clicks.set(clicks.get() + 1)
                });
            let style = super::Backdrop {
                body: 0x112233,
                header: 0x223344,
                outline: 0xf003a7,
                hover_outline: 0x03f0a7,
                stroke: 1.0 / window.scale_factor(),
                header_height: 12.0,
                header_gradient: None,
                notch: super::Notch::new(true),
                muted_hatch: false,
            };
            div()
                .relative()
                .w(px(201.0))
                .h(px(50.0))
                .debug_selector(|| "resolved-hover-lane".into())
                .children([super::backdrop_shell(
                    body,
                    0.127,
                    0.197,
                    style,
                    true,
                    || "resolved-hover-edge".into(),
                )])
        }
    }
    let clicks = Rc::new(Cell::new(0));
    let handle = *cx.add_window(|_, _| Fixture(clicks.clone()));
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let body = visual.debug_bounds("resolved-hover-body").unwrap();
    let edge = visual.debug_bounds("resolved-hover-edge").unwrap();
    let scale = visual.update(|window, _| window.scale_factor());
    assert_eq!(edge.left(), body.right());
    let has_edge_color = |visual: &mut VisualTestContext, color| {
        visual
            .rendered_filled_quads("resolved-hover-lane")
            .iter()
            .any(|(bounds, actual)| {
                bounds.left() == edge.left().scale(scale)
                    && *actual == gpui::Background::from(rgb(color))
            })
    };
    assert!(has_edge_color(&mut visual, 0xf003a7));
    visual.simulate_mouse_move(body.center(), None, Modifiers::default());
    visual.run_until_parked();
    assert!(has_edge_color(&mut visual, 0x03f0a7));
    visual.simulate_click(body.center(), Modifiers::default());
    assert_eq!(clicks.get(), 1);
}

#[gpui::test]
#[ignore = "manual optimized clip-edge paint profile; no native acceptance"]
fn profile_clip_edge_paint_composition(cx: &mut TestAppContext) {
    use gpui::{Context, Render, Window, canvas, div, prelude::*, px, relative, rgb, size};
    use std::{cell::Cell, rc::Rc, time::Instant};
    struct Fixture(Rc<Cell<bool>>);
    impl Render for Fixture {
        fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl gpui::IntoElement {
            let resolved = self.0.get();
            let stroke = 1.0 / window.scale_factor();
            let mut root = div().w(px(1280.0)).h(px(600.0)).flex().flex_col();
            for row_index in 0..12 {
                let mut row = div().relative().w_full().h(px(40.0)).flex_shrink_0();
                for column in 0..16 {
                    let notch = super::Notch::new((row_index + column) % 2 == 0);
                    let style = super::Backdrop {
                        body: 0x253546,
                        header: 0x344b64,
                        outline: 0x99aabb,
                        hover_outline: 0x99aabb,
                        stroke,
                        header_height: 18.0,
                        header_gradient: None,
                        notch: notch.clone(),
                        muted_hatch: false,
                    };
                    let observe = notch.clone();
                    let paint_style = style.clone();
                    let paint = canvas(
                        move |bounds, _, _| observe.observe(bounds),
                        move |bounds, _, window, cx| {
                            let color = rgb(paint_style.outline).into();
                            super::paint_backdrop(bounds, &paint_style, color, window, cx);
                            if resolved {
                                super::paint_resolved_trailing(bounds, &paint_style, color, window);
                            }
                        },
                    )
                    .absolute()
                    .inset_0();
                    let mut clip = div()
                        .absolute()
                        .left(relative(column as f32 / 16.0))
                        .w(relative(1.0 / 16.0))
                        .top_0()
                        .bottom_0()
                        .children([paint]);
                    if !resolved {
                        clip = clip.children([super::trailing_edge(
                            notch,
                            style.outline,
                            style.outline,
                        )
                        .absolute()
                        .left(relative(1.0))
                        .top_0()
                        .bottom_0()
                        .w(px(stroke))]);
                    }
                    row = row.children([clip]);
                }
                root = root.children([row]);
            }
            root
        }
    }
    let resolved = Rc::new(Cell::new(false));
    let handle = *cx.add_window(|_, _| Fixture(resolved.clone()));
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1280.0), px(600.0)));
    visual.run_until_parked();
    let mut samples = [Vec::new(), Vec::new()];
    for iteration in 0..100 {
        let mode = matches!(iteration % 4, 1 | 2);
        resolved.set(mode);
        let start = Instant::now();
        visual.update(|window, _| window.refresh());
        visual.run_until_parked();
        let elapsed = start.elapsed();
        if iteration >= 20 {
            samples[usize::from(mode)].push(elapsed);
        }
    }
    for (name, mut durations) in ["legacy_child", "resolved_canvas"].into_iter().zip(samples) {
        durations.sort_unstable();
        println!(
            "CLIP_EDGE_PROFILE mode={name} clips=192 scale=2 warmup=20 samples={} median_us={:.3} p95_us={:.3}",
            durations.len(),
            durations[durations.len() / 2].as_secs_f64() * 1e6,
            durations[durations.len() * 95 / 100].as_secs_f64() * 1e6
        );
    }
}
