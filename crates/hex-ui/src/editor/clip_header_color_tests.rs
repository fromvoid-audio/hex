//! Actual title-strip paint with disposable worker/catalog startup.
use super::super::{EditorView, test_environment::Environment, viewport::Viewport};
use crate::theme;
use gpui::{AppContext, Entity, Modifiers, MouseButton, TestAppContext, VisualTestContext};
use hex_project::{BeatTime, ClipFlavor, ClipId, Command, Created, ElementColor, TrackId};
use hex_session::service::{Event, Request, Service};
use std::{sync::Arc, time::Duration};

struct Fixture {
    _environment: Arc<Environment>,
    window: gpui::AnyWindowHandle,
    editor: Entity<EditorView>,
    track: TrackId,
    audio: ClipId,
    midi: ClipId,
}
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
        std::thread::sleep(Duration::from_millis(2));
    }
}
fn fixture(cx: &mut TestAppContext) -> Fixture {
    fixture_with_environment(cx, Environment::new().unwrap())
}
fn fixture_with_environment(cx: &mut TestAppContext, environment: Arc<Environment>) -> Fixture {
    cx.update(super::super::bind_editor_keys);
    let directory = environment.root();
    std::fs::create_dir_all(directory.join("samples")).unwrap();
    let wav = directory.join("samples/clip-title.wav");
    let count = 96_000_u32;
    let mut bytes = Vec::new();
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(36 + count * 2).to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt ");
    bytes.extend_from_slice(&16_u32.to_le_bytes());
    bytes.extend_from_slice(&1_u16.to_le_bytes());
    bytes.extend_from_slice(&1_u16.to_le_bytes());
    bytes.extend_from_slice(&48_000_u32.to_le_bytes());
    bytes.extend_from_slice(&96_000_u32.to_le_bytes());
    bytes.extend_from_slice(&2_u16.to_le_bytes());
    bytes.extend_from_slice(&16_u16.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&(count * 2).to_le_bytes());
    for _ in 0..count {
        bytes.extend_from_slice(&8192_i16.to_le_bytes());
    }
    std::fs::write(&wav, bytes).unwrap();
    let service = Service::new(48_000, 16, 8_000_000).unwrap();
    next(&service);
    service.submit(Request::Import(wav.clone())).unwrap();
    let event = next(&service);
    let source = &event.state.project.tracks()[0];
    let track = source.id();
    let audio = source.clips()[0].id();
    service
        .submit(Request::Edit(Command::from(
            hex_project::TrackCommand::SetTrackColor {
                track,
                color: ElementColor::Cyan,
            },
        )))
        .unwrap();
    next(&service);
    service
        .submit(Request::Edit(Command::from(
            hex_project::MidiCommand::PlaceMidiClip {
                track,
                start: BeatTime::from_quarters(6).unwrap(),
                length: BeatTime::ONE,
            },
        )))
        .unwrap();
    let event = next(&service);
    let Created::Clip(midi) = event.created.unwrap() else {
        panic!("MIDI clip")
    };
    service
        .submit(Request::Edit(Command::from(
            hex_project::ClipCommand::SetClipFlavor {
                clip: audio,
                flavor: ClipFlavor::Muted,
            },
        )))
        .unwrap();
    next(&service);
    service
        .submit(Request::Edit(Command::from(
            hex_project::ClipCommand::SetClipFlavor {
                clip: midi,
                flavor: ClipFlavor::Accent,
            },
        )))
        .unwrap();
    let event = next(&service);
    let window = *cx.add_window(|_, _| gpui::Empty);
    let editor = cx
        .update_window(window, |_, window, cx| {
            let editor = window.replace_root(cx, |window, cx| {
                EditorView::new_for_test_with_environment(
                    window,
                    cx,
                    service,
                    Arc::clone(&environment),
                )
            });
            editor.update(cx, |v, cx| {
                assert!(Arc::ptr_eq(&environment, &v.test_environment));
                assert_eq!(v.browser.directory, directory.join("samples"));
                assert_eq!(v.browser.places, vec![directory.join("samples")]);
                v.state = Some(event.state);
                v.viewport = Some(Viewport {
                    start: 0,
                    length: 192_000,
                });
                v.focus.focus(window);
                cx.notify();
            });
            editor
        })
        .unwrap();
    Fixture {
        _environment: environment,
        window,
        editor,
        track,
        audio,
        midi,
    }
}
fn selector(prefix: &str, clip: ClipId) -> &'static str {
    Box::leak(format!("{prefix}-{}", clip.value()).into_boxed_str())
}
fn assert_header_geometry(visual: &mut VisualTestContext, clip: ClipId) {
    let header = selector("clip-name", clip);
    let bounds = visual.debug_bounds(header).unwrap();
    assert_eq!(bounds.size.height, gpui::px(14.0));
    let (_, widths, _) = visual.rendered_border(header).unwrap();
    let scale = visual.update(|window, _| window.scale_factor());
    assert_eq!(f64::from(widths.bottom), f64::from(scale));
    let label = visual
        .debug_bounds(selector("clip-name-label", clip))
        .unwrap();
    assert_eq!(label.size.height, gpui::px(14.0));
    assert!((f32::from(label.center().y - bounds.center().y) + 0.5).abs() <= 0.5);
}
fn click(v: &mut VisualTestContext, clip: ClipId, modifiers: Modifiers) {
    let p = v
        .debug_bounds(selector("clip-name", clip))
        .unwrap()
        .center();
    v.simulate_mouse_down(p, MouseButton::Left, modifiers);
    v.simulate_mouse_up(p, MouseButton::Left, modifiers);
    v.run_until_parked();
}
fn pump(editor: &Entity<EditorView>, visual: &mut VisualTestContext) {
    let until = crate::test_wait::hang_deadline();
    loop {
        let done = editor.update(&mut *visual, |v, cx| {
            if v.tick(cx) {
                cx.notify();
            }
            v.worker_requests_pending == 0 && v.pending_requests.is_empty()
        });
        if done {
            visual.run_until_parked();
            return;
        }
        assert!(
            std::time::Instant::now() < until,
            "pump: hang guard expired"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[gpui::test]
fn clip_titles_paint_inherited_flavor_colors_through_selection_and_recolor(
    cx: &mut TestAppContext,
) {
    let f = fixture(cx);
    let mut visual = VisualTestContext::from_window(f.window, cx);
    visual.update(|window, _| window.activate_window());
    visual.run_until_parked();
    let bounds =
        [f.audio, f.midi].map(|id| visual.debug_bounds(selector("clip-name", id)).unwrap());
    for clip in [f.audio, f.midi] {
        assert_header_geometry(&mut visual, clip);
    }
    let original_audio = f.editor.read_with(&visual, |v, _| {
        v.state
            .as_ref()
            .unwrap()
            .project
            .clip(f.audio)
            .unwrap()
            .clone()
    });
    let original_midi = f.editor.read_with(&visual, |v, _| {
        v.state
            .as_ref()
            .unwrap()
            .project
            .midi_clip(f.midi)
            .unwrap()
            .clone()
    });
    for color in [ElementColor::Cyan, ElementColor::Rose] {
        if color == ElementColor::Rose {
            f.editor.update(&mut visual, |v, _| {
                v.enqueue(Request::Edit(Command::from(
                    hex_project::TrackCommand::SetTrackColor {
                        track: f.track,
                        color,
                    },
                )));
            });
            pump(&f.editor, &mut visual);
        }
        for select in [false, true] {
            if select {
                click(&mut visual, f.audio, Modifiers::default());
                click(
                    &mut visual,
                    f.midi,
                    Modifiers {
                        platform: true,
                        ..Modifiers::default()
                    },
                );
            } else {
                f.editor.update(&mut visual, |v, cx| {
                    v.selected_clip = None;
                    v.reconcile_clip_selection();
                    cx.notify();
                });
                visual.run_until_parked();
            }
            visual.simulate_mouse_move(
                gpui::point(gpui::px(0.0), gpui::px(0.0)),
                None,
                Modifiers::default(),
            );
            visual.run_until_parked();
            for (i, (clip, flavor, prefix)) in [
                (f.audio, ClipFlavor::Muted, "clip-visual"),
                (f.midi, ClipFlavor::Accent, "midi-clip-visual"),
            ]
            .into_iter()
            .enumerate()
            {
                let header = selector("clip-name", clip);
                let actual = visual
                    .rendered_background(header)
                    .expect("actual completed title quad");
                let expected = theme::clip_fill(&visual, color, flavor, false);
                assert_eq!(
                    actual,
                    gpui::Background::from(gpui::rgb(expected)),
                    "painted title {clip:?} {color:?} {flavor:?} selected={select}"
                );
                assert_ne!(
                    actual,
                    gpui::Background::from(gpui::rgb(theme::color_in(
                        &visual,
                        theme::PaletteRole::Raised
                    ))),
                    "title retains inherited hue"
                );
                assert_eq!(
                    visual.rendered_background(selector(prefix, clip)).unwrap(),
                    gpui::Background::from(gpui::rgb(theme::arrangement_clip_body_fill(
                        expected, select
                    ))),
                    "actual audio/MIDI body retains its selection fill"
                );
                let (divider_color, divider_widths, _) = visual.rendered_border(header).unwrap();
                assert!(divider_widths.bottom > gpui::ScaledPixels::default());
                assert!(
                    divider_widths.bottom
                        <= gpui::ScaledPixels::from(
                            visual.update(|window, _| window.scale_factor())
                        )
                );
                assert_eq!(divider_widths.top, gpui::ScaledPixels::default());
                assert_eq!(divider_widths.left, gpui::ScaledPixels::default());
                assert_eq!(divider_widths.right, gpui::ScaledPixels::default());
                let ink = theme::readable_text(
                    expected,
                    theme::color_in(&visual, theme::PaletteRole::Text),
                );
                assert_eq!(divider_color, gpui::rgba((ink << 8) | 0x70).into());
                assert_eq!(
                    visual.debug_bounds(header).unwrap(),
                    bounds[i],
                    "colors and selection preserve header hit bounds"
                );
                let outer = visual.debug_bounds(selector(prefix, clip)).unwrap();
                assert!(
                    bounds[i].top() >= outer.top() && bounds[i].bottom() <= outer.bottom(),
                    "minimum row contains title strip"
                );
                assert_eq!(
                    visual.rendered_border(selector(prefix, clip)).unwrap().0,
                    gpui::Hsla::from(gpui::rgb(if select {
                        theme::color_in(&visual, theme::PaletteRole::Primary)
                    } else {
                        theme::color_in(&visual, theme::PaletteRole::ClipOutline)
                    })),
                    "selection outline remains independent"
                );
                eprintln!(
                    "title painted clip={} hue={color:?} flavor={flavor:?} selected={select} fill={expected:06x}",
                    clip.value()
                );
            }
        }
    }
    // Existing header selection and inline-name focus still own their inputs.
    click(&mut visual, f.audio, Modifiers::default());
    visual.simulate_keystrokes("cmd-r");
    visual.run_until_parked();
    assert!(
        visual
            .debug_bounds("clip-name-input")
            .unwrap()
            .intersects(&bounds[0])
    );
    visual.simulate_input("title draft");
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    // The compact row still has a stable 14px name strip and a separately
    // selected container surface; both members retain the same policy.
    visual.simulate_keystrokes("cmd-h");
    visual.run_until_parked();
    for selected in [true, false] {
        if selected {
            click(&mut visual, f.audio, Modifiers::default());
            click(
                &mut visual,
                f.midi,
                Modifiers {
                    platform: true,
                    ..Modifiers::default()
                },
            );
        } else {
            f.editor.update(&mut visual, |v, cx| {
                v.selected_clip = None;
                v.reconcile_clip_selection();
                cx.notify();
            });
        }
        visual.run_until_parked();
        for (clip, flavor, prefix) in [
            (f.audio, ClipFlavor::Muted, "clip-visual"),
            (f.midi, ClipFlavor::Accent, "midi-clip-visual"),
        ] {
            let header = theme::clip_fill(&visual, ElementColor::Rose, flavor, false);
            let body = theme::arrangement_clip_body_fill(header, selected);
            let outer = visual.debug_bounds(selector(prefix, clip)).unwrap();
            assert!(f32::from(outer.size.height) <= super::super::track_layout::HEADER_ONLY_HEIGHT);
            assert_eq!(
                visual.rendered_background(selector("clip-name", clip)),
                Some(gpui::rgb(header).into())
            );
            assert_eq!(
                visual.rendered_background(selector(prefix, clip)),
                Some(gpui::rgb(body).into())
            );
            if selected {
                assert_ne!(
                    body, header,
                    "compact selection visibly lifts the container"
                );
            }
        }
    }
    f.editor.read_with(&visual, |v, _| {
        assert!(v.interaction.clip_name_edit.is_none());
        let project = &v.state.as_ref().unwrap().project;
        assert_eq!(project.clip(f.audio).unwrap(), &original_audio);
        assert_eq!(project.midi_clip(f.midi).unwrap(), &original_midi);
    });
}

#[gpui::test]
fn console_audio_midi_flavors_follow_shared_fill_and_history_without_geometry_changes(
    cx: &mut TestAppContext,
) {
    let f = fixture(cx);
    let mut visual = VisualTestContext::from_window(f.window, cx);
    let mut cells = Vec::new();
    for (source, audio) in [(f.audio, true), (f.midi, false)] {
        f.editor.update(&mut visual, |v, _| {
            assert!(v.enqueue(Request::Edit(Command::from(
                hex_project::ClipCommand::AddScene {
                    name: "colors".into()
                }
            ))));
        });
        pump(&f.editor, &mut visual);
        let scene = f.editor.read_with(&visual, |v, _| {
            v.state
                .as_ref()
                .unwrap()
                .project
                .scenes()
                .last()
                .unwrap()
                .id()
        });
        f.editor.update(&mut visual, |v, _| {
            let command = if audio {
                Command::from(
                    hex_project::ClipCommand::CopyArrangementAudioClipToSession { source, scene },
                )
            } else {
                Command::from(hex_project::ClipCommand::CopyArrangementMidiToSession {
                    source,
                    scene,
                })
            };
            assert!(v.enqueue(Request::Edit(command)));
        });
        pump(&f.editor, &mut visual);
        let clip = f.editor.read_with(&visual, |v, _| {
            match v
                .state
                .as_ref()
                .unwrap()
                .project
                .session_cell(f.track, scene)
                .unwrap()
            {
                hex_project::SessionCellContent::Audio(clip) => clip.id(),
                hex_project::SessionCellContent::Midi(clip) => clip.id(),
                hex_project::SessionCellContent::Stop => panic!("copied clip cell"),
            }
        });
        cells.push((scene, clip, audio));
    }
    f.editor.update(&mut visual, |v, cx| {
        v.mode = super::super::EditorMode::Session;
        cx.notify();
    });
    visual.run_until_parked();
    for (scene, clip, audio) in cells {
        let cell = Box::leak(
            format!("console-cell-{}-{}", f.track.value(), scene.value()).into_boxed_str(),
        );
        let bounds = visual.debug_bounds(cell).unwrap();
        let surface = selector("console-clip", clip);
        let painted = visual.debug_bounds(surface).unwrap();
        assert_eq!(bounds.size.height, gpui::px(31.0));
        assert_eq!(painted.size.height, gpui::px(26.0));
        assert!(painted.left() > bounds.left() && painted.right() < bounds.right());
        super::super::clip_boundary::tests::assert_open_upper_right(
            &mut visual,
            surface,
            selector("console-clip-trailing", clip),
            None,
        );
        let label = visual
            .debug_bounds(selector("clip-name-label", clip))
            .unwrap();
        let launch = Box::leak(
            format!(
                "launch-{}-{}-{}",
                if audio { "audio" } else { "midi" },
                f.track.value(),
                scene.value(),
            )
            .into_boxed_str(),
        );
        let launch = visual.debug_bounds(launch).unwrap();
        assert_eq!(launch.size, gpui::size(gpui::px(19.0), gpui::px(19.0)));
        assert!(launch.left() >= painted.left() && launch.right() < label.left());
        assert!(launch.top() >= painted.top() && launch.bottom() <= painted.bottom());
        assert_eq!(label.size.height, gpui::px(14.0));
        assert!((f32::from(label.center().y - bounds.center().y)).abs() <= 0.5);
        for hue in [ElementColor::Cyan, ElementColor::Rose] {
            f.editor.update(&mut visual, |v, _| {
                assert!(v.enqueue(Request::Edit(Command::from(
                    hex_project::TrackCommand::SetTrackColor {
                        track: f.track,
                        color: hue
                    }
                ))));
            });
            pump(&f.editor, &mut visual);
            for flavor in [
                ClipFlavor::Muted,
                ClipFlavor::Accent,
                ClipFlavor::Rgb([7, 136, 255]),
            ] {
                f.editor.update(&mut visual, |v, _| {
                    assert!(v.enqueue(Request::Edit(Command::from(
                        hex_project::ClipCommand::SetClipFlavor { clip, flavor }
                    ))));
                });
                pump(&f.editor, &mut visual);
                let before = f
                    .editor
                    .read_with(&visual, |v, _| v.state.as_ref().unwrap().project.clone());
                for selected in [false, true] {
                    f.editor.update(&mut visual, |v, cx| {
                        v.session_grid.selected_cell = selected.then_some((f.track, scene));
                        cx.notify();
                    });
                    visual.run_until_parked();
                    assert_eq!(
                        visual.rendered_background(surface).unwrap(),
                        gpui::Background::from(gpui::rgb(theme::clip_fill(
                            &visual, hue, flavor, selected
                        )))
                    );
                    assert_eq!(visual.debug_bounds(cell).unwrap(), bounds);
                }
                f.editor.update(&mut visual, |v, _| {
                    assert!(v.enqueue(Request::Edit(Command::from(
                        hex_project::ClipCommand::SetClipFlavor {
                            clip,
                            flavor: flavor.toggled()
                        }
                    ))))
                });
                pump(&f.editor, &mut visual);
                f.editor
                    .update(&mut visual, |v, _| assert!(v.enqueue(Request::Undo)));
                pump(&f.editor, &mut visual);
                f.editor.read_with(&visual, |v, _| {
                    assert_eq!(v.state.as_ref().unwrap().project, before)
                });
                f.editor
                    .update(&mut visual, |v, _| assert!(v.enqueue(Request::Redo)));
                pump(&f.editor, &mut visual);
                let selected = f.editor.read_with(&visual, |v, _| {
                    assert_eq!(
                        v.state.as_ref().unwrap().project.clip_flavor(clip),
                        Some(flavor.toggled())
                    );
                    // Existing history reconciliation may retire cell selection;
                    // compare the actual painted state, not a fabricated focus.
                    v.session_grid.selected_cell == Some((f.track, scene))
                });
                assert_eq!(
                    visual.rendered_background(surface).unwrap(),
                    gpui::Background::from(gpui::rgb(theme::clip_fill(
                        &visual,
                        hue,
                        flavor.toggled(),
                        selected
                    )))
                );
            }
        }
        f.editor.update(&mut visual, |v, _| {
            assert!(v.enqueue(Request::Edit(Command::from(
                hex_project::ClipCommand::SetClipActive {
                    clip,
                    active: false
                }
            ))));
        });
        pump(&f.editor, &mut visual);
        let inactive_fill = f.editor.read_with(&visual, |v, cx| {
            let project = &v.state.as_ref().unwrap().project;
            theme::clip_activity_fill(
                cx,
                project.track(f.track).unwrap().color(),
                project.clip_flavor(clip).unwrap(),
                v.session_grid.selected_cell == Some((f.track, scene)),
                false,
            )
        });
        assert_eq!(
            visual.rendered_background(surface),
            Some(gpui::rgb(inactive_fill).into())
        );
        for command in [
            Command::from(hex_project::ClipCommand::ClearSessionCell {
                track: f.track,
                scene,
            }),
            Command::from(hex_project::ClipCommand::SetSessionStopCell {
                track: f.track,
                scene,
            }),
        ] {
            f.editor.update(&mut visual, |v, _| {
                assert!(v.enqueue(Request::Edit(command)))
            });
            pump(&f.editor, &mut visual);
            assert!(
                visual.debug_bounds(surface).is_none(),
                "empty/stop cells have no colored clip"
            );
            let role = f.editor.read_with(&visual, |v, _| {
                if v.session_grid.selected_cell == Some((f.track, scene)) {
                    theme::PaletteRole::Raised
                } else {
                    theme::PaletteRole::Background
                }
            });
            assert_eq!(
                visual.rendered_background(cell),
                Some(gpui::rgb(theme::color_in(&visual, role)).into())
            );
            assert_eq!(visual.debug_bounds(cell).unwrap(), bounds);
        }
    }
}

#[gpui::test]
fn disabled_audio_and_midi_clips_paint_neutral_bodies_and_titles_and_restore_color(
    cx: &mut TestAppContext,
) {
    let f = fixture(cx);
    let mut visual = VisualTestContext::from_window(f.window, cx);
    f.editor.update(&mut visual, |view, cx| {
        view.selected_clip = None;
        view.reconcile_clip_selection();
        cx.notify();
    });
    visual.run_until_parked();
    f.editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(Request::Edit(Command::from(
            hex_project::MidiCommand::AddMidiNote {
                clip: f.midi,
                start: BeatTime::ZERO,
                duration: BeatTime::ONE,
                pitch: 60,
                channel: 0,
                velocity: 100,
            }
        ))));
    });
    pump(&f.editor, &mut visual);
    for active in [false, true] {
        f.editor.update(&mut visual, |view, _| {
            view.timeline_caches
                .waveform_geometry_cache
                .borrow_mut()
                .clear_paint_samples();
            view.timeline_caches
                .clip_title_cache
                .borrow_mut()
                .clear_for_test();
        });
        for clip in [f.audio, f.midi] {
            f.editor.update(&mut visual, |view, _| {
                assert!(view.enqueue(Request::Edit(Command::from(
                    hex_project::ClipCommand::SetClipActive { clip, active }
                ))));
            });
            pump(&f.editor, &mut visual);
        }
        for (clip, flavor, prefix) in [
            (f.audio, ClipFlavor::Muted, "clip-visual"),
            (f.midi, ClipFlavor::Accent, "midi-clip-visual"),
        ] {
            let fill =
                theme::clip_activity_fill(&visual, ElementColor::Cyan, flavor, false, active);
            let expected: gpui::Background = gpui::rgb(fill).into();
            assert_eq!(
                visual.rendered_background(selector(prefix, clip)),
                Some(expected)
            );
            assert_eq!(
                visual.rendered_background(selector("clip-name", clip)),
                Some(expected)
            );
            let expected_title_color = theme::clip_activity_text(&visual, fill, active);
            let clip_name = f.editor.read_with(&visual, |view, _| {
                view.state
                    .as_ref()
                    .unwrap()
                    .project
                    .clip_name(clip)
                    .unwrap()
                    .to_owned()
            });
            assert!(
                f.editor.read_with(&visual, |view, _| {
                    view.timeline_caches
                        .clip_title_cache
                        .borrow()
                        .has_cached_color(&clip_name, expected_title_color)
                }),
                "clip title color must follow clip activation (active={active}, color={expected_title_color:06x})"
            );
            if !active {
                let full_text = theme::clip_activity_text(&visual, fill, true);
                assert_ne!(expected_title_color, full_text);
                assert!(
                    !f.editor.read_with(&visual, |view, _| {
                        view.timeline_caches
                            .clip_title_cache
                            .borrow()
                            .has_cached_color(&clip_name, full_text)
                    }),
                    "muted clip title must not paint with full-contrast active text"
                );
            }
        }
        let notes = visual.rendered_filled_quads(selector("clip-notes", f.midi));
        let black: gpui::Background = gpui::rgb(0).into();
        let midi_fill = theme::clip_activity_fill(
            &visual,
            ElementColor::Cyan,
            ClipFlavor::Accent,
            false,
            active,
        );
        let (note_rgb, note_opacity) = theme::clip_note_preview_ink(&visual, midi_fill, active);
        let expected_note = gpui::Background::from(gpui::rgb(note_rgb)).opacity(note_opacity);
        assert!(
            notes.iter().any(|(_, color)| *color == expected_note),
            "MIDI note paint must reflect activation: {notes:?}",
        );
        if !active {
            assert!(notes.iter().all(|(_, color)| *color != black));
            let ink = f.editor.read_with(&visual, |view, _| {
                view.timeline_caches
                    .waveform_geometry_cache
                    .borrow()
                    .painted_waveforms()
                    .back()
                    .expect("the muted clip still paints a waveform")
                    .colors
                    .waveform
            });
            let fill = theme::clip_activity_fill(
                &visual,
                ElementColor::Cyan,
                ClipFlavor::Muted,
                false,
                false,
            );
            assert_eq!(ink >> 16, ink & 0xff);
            assert_eq!(ink >> 16, (ink >> 8) & 0xff);
            assert!(theme::contrast_ratio(ink, fill) < 3.0);
            for (clip, prefix) in [(f.audio, "clip-visual"), (f.midi, "midi-clip-visual")] {
                click(&mut visual, clip, Modifiers::default());
                let surface = selector(prefix, clip);
                assert_eq!(
                    visual.rendered_background(surface),
                    Some(
                        gpui::rgb(theme::arrangement_clip_activity_body_fill(
                            fill, true, false
                        ))
                        .into()
                    )
                );
                let outline = visual.rendered_border(surface).unwrap().0;
                assert_eq!(outline.s, 0.0, "muted selection remains neutral");
                assert_eq!(
                    outline,
                    gpui::Hsla::from(gpui::rgb(theme::clip_activity_outline(
                        &visual,
                        false,
                        theme::PaletteRole::Primary
                    )))
                );
            }
            f.editor.update(&mut visual, |view, cx| {
                view.selected_clip = None;
                view.reconcile_clip_selection();
                cx.notify();
            });
            visual.run_until_parked();
        }
    }
}

#[gpui::test]
fn clip_color_override_survives_track_recolor_until_reset(cx: &mut TestAppContext) {
    let f = fixture(cx);
    let mut visual = VisualTestContext::from_window(f.window, cx);
    visual.run_until_parked();
    let header = selector("clip-name", f.audio);
    let open = |visual: &mut VisualTestContext| {
        let p = visual.debug_bounds(header).unwrap().center();
        visual.simulate_mouse_down(p, MouseButton::Right, Modifiers::default());
        visual.simulate_mouse_up(p, MouseButton::Right, Modifiers::default());
        visual.run_until_parked();
        visual.simulate_keystrokes("enter");
        visual.run_until_parked();
        assert!(visual.debug_bounds("clip-color-field").is_some());
    };
    let original = visual.rendered_background(header).unwrap();
    open(&mut visual);
    let field = visual.debug_bounds("clip-color-field").unwrap().center();
    visual.simulate_click(field, Modifiers::default());
    visual.simulate_keystrokes("escape");
    pump(&f.editor, &mut visual);
    assert_eq!(visual.rendered_background(header), Some(original));
    for command in [
        Command::from(hex_project::ClipCommand::SetClipFlavor {
            clip: f.audio,
            flavor: ClipFlavor::Rgb([7, 136, 255]),
        }),
        Command::from(hex_project::TrackCommand::SetTrackColor {
            track: f.track,
            color: ElementColor::Rose,
        }),
    ] {
        f.editor.update(&mut visual, |view, _| {
            assert!(view.enqueue(Request::Edit(command)))
        });
        pump(&f.editor, &mut visual);
        assert_eq!(
            visual.rendered_background(header),
            Some(gpui::rgb(0x0788ff).into())
        );
    }
    open(&mut visual);
    visual.simulate_keystrokes("down enter");
    pump(&f.editor, &mut visual);
    let inherited = theme::clip_fill(&visual, ElementColor::Rose, ClipFlavor::Muted, false);
    assert_eq!(
        visual.rendered_background(header),
        Some(gpui::rgb(inherited).into())
    );
    f.editor
        .update(&mut visual, |view, _| assert!(view.enqueue(Request::Undo)));
    pump(&f.editor, &mut visual);
    assert_eq!(
        visual.rendered_background(header),
        Some(gpui::rgb(0x0788ff).into())
    );
}

#[gpui::test]
fn clip_color_live_range_preview_cancels_or_commits_one_edit(cx: &mut TestAppContext) {
    let f = fixture(cx);
    let mut visual = VisualTestContext::from_window(f.window, cx);
    let edit = |v: &mut VisualTestContext, command| {
        f.editor
            .update(v, |view, _| assert!(view.enqueue(Request::Edit(command))));
        pump(&f.editor, v);
    };
    edit(
        &mut visual,
        Command::from(hex_project::TrackCommand::AddTrack {
            name: "colors".into(),
        }),
    );
    let second = f.editor.read_with(&visual, |v, _| {
        v.state()
            .unwrap()
            .project
            .tracks()
            .iter()
            .find(|t| t.id() != f.track)
            .unwrap()
            .id()
    });
    for beat in [0, 3] {
        edit(
            &mut visual,
            Command::from(hex_project::MidiCommand::PlaceMidiClip {
                track: second,
                start: BeatTime::from_quarters(beat).unwrap(),
                length: BeatTime::ONE,
            }),
        );
    }
    let (outside, inside) = f.editor.read_with(&visual, |v, _| {
        let clips = v
            .state()
            .unwrap()
            .project
            .track(second)
            .unwrap()
            .midi_clips();
        (clips[0].id(), clips[1].id())
    });
    let headers = [f.audio, f.midi, inside, outside].map(|clip| selector("clip-name", clip));
    let range = super::super::time_selection::TimeSelection {
        anchor_track: Some(f.track),
        end_track: Some(second),
        anchor_frame: 24_000,
        end_frame: 160_000,
    };
    f.editor.update(&mut visual, |view, cx| {
        view.interaction.edit_cursor = Some(super::super::edit_cursor::EditCursor::new(
            Some(f.track),
            range.anchor_frame,
            view.project_generation,
        ));
        view.interaction.time_selection = Some(range);
        cx.notify();
    });
    visual.run_until_parked();
    let colors = |v: &mut VisualTestContext| headers.map(|h| v.rendered_background(h).unwrap());
    let original = colors(&mut visual);
    assert_ne!(original[0], original[1]);
    let revision = f
        .editor
        .read_with(&visual, |v, _| v.state().unwrap().revision);
    for cancel in [true, false] {
        let p = visual.debug_bounds(headers[0]).unwrap().center();
        visual.simulate_mouse_down(p, MouseButton::Right, Modifiers::default());
        visual.simulate_mouse_up(p, MouseButton::Right, Modifiers::default());
        visual.run_until_parked();
        f.editor.update(&mut visual, |view, cx| {
            view.tick_edit_cursor(std::time::Instant::now(), &*cx);
            assert_eq!(view.interaction.time_selection, Some(range));
        });
        visual.simulate_keystrokes("enter");
        visual.run_until_parked();
        let field = visual.debug_bounds("clip-color-field").unwrap();
        visual.simulate_mouse_down(field.center(), MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        let first = colors(&mut visual);
        f.editor.read_with(&visual, |v, _| {
            assert_eq!(v.interaction.time_selection, Some(range));
            let project = &v.state().unwrap().project;
            let preview = |clip| v.displayed_clip_flavor(clip, project.clip_flavor(clip).unwrap());
            assert_eq!(preview(f.audio), preview(f.midi));
            assert_eq!(preview(f.audio), preview(inside));
        });
        assert_ne!(
            first, original,
            "the preview should reach the clips before release"
        );
        assert_eq!(first[0], first[1]);
        assert_eq!(first[0], first[2]);
        assert_eq!(
            first[3], original[3],
            "a clip ending at the left edge is outside"
        );
        let at = gpui::point(field.left() + gpui::px(10.), field.top() + gpui::px(10.));
        visual.simulate_mouse_move(at, Some(MouseButton::Left), Modifiers::default());
        visual.run_until_parked();
        let picked = colors(&mut visual);
        assert_ne!(picked, first);
        assert_eq!(picked[0], picked[1]);
        assert_eq!(picked[0], picked[2]);
        assert_eq!(picked[3], original[3]);
        visual.simulate_mouse_up(at, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        f.editor.read_with(&visual, |v, _| {
            assert_eq!(v.state().unwrap().revision, revision);
            assert!(
                v.interaction
                    .context_menu
                    .as_ref()
                    .unwrap()
                    .items
                    .iter()
                    .all(|i| i.label != "apply color")
            );
        });
        if cancel {
            visual.simulate_keystrokes("escape");
        } else {
            visual.simulate_click(
                gpui::point(gpui::px(4.), gpui::px(4.)),
                Modifiers::default(),
            );
        }
        pump(&f.editor, &mut visual);
        f.editor.read_with(&visual, |v, _| {
            assert!(v.interaction.context_menu.is_none());
            assert_eq!(v.state().unwrap().revision, revision + u64::from(!cancel));
        });
        if cancel {
            assert_eq!(colors(&mut visual), original);
            f.editor.read_with(&visual, |v, _| {
                assert_eq!(v.interaction.time_selection, Some(range));
            });
        } else {
            assert_eq!(colors(&mut visual), picked);
            for (request, expected) in [(Request::Undo, original), (Request::Redo, picked)] {
                f.editor
                    .update(&mut visual, |v, _| assert!(v.enqueue(request)));
                pump(&f.editor, &mut visual);
                assert_eq!(colors(&mut visual), expected);
            }
        }
    }
}
