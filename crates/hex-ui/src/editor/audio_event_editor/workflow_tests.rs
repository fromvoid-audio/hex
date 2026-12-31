use super::*;
pub(super) use crate::editor::clip_drag_ui_test::pump_move as pump;
use crate::editor::clip_drag_ui_test::upper_rail_owned_fixture;
use gpui::{Entity, Modifiers, MouseButton, TestAppContext, VisualTestContext, point, px, size};
use hex_project::Command;
use hex_session::service::Request;
use std::sync::Arc;

#[gpui::test]
fn events_use_arrangement_title_and_edge_geometry(cx: &mut TestAppContext) {
    use crate::editor::clip_name::CLIP_NAME_HEIGHT;
    let (_files, mut visual, editor, clip) = open(cx);
    edit(
        &mut visual,
        &editor,
        clip,
        AudioEventEdit::Split { at: 48_000 },
    );
    let event = visual.debug_bounds("audio-event-1").unwrap();
    let title = visual.debug_bounds("audio-event-1-active").unwrap();
    assert_eq!(title.size.height, px(CLIP_NAME_HEIGHT));
    assert!((title.left() - event.left()).abs() <= px(1.));
    assert!((title.right() - event.right()).abs() <= px(1.));
    let seam = visual.debug_bounds("audio-event-trailing-1").unwrap();
    let second = visual.debug_bounds("audio-event-2").unwrap();
    assert!((seam.left() - second.left()).abs() <= px(1.));
    assert!(seam.size.width <= px(1.));
    edit(
        &mut visual,
        &editor,
        clip,
        AudioEventEdit::SetActive {
            events: vec![1],
            active: false,
        },
    );
    assert_eq!(
        visual.debug_bounds("audio-event-1-inactive").unwrap(),
        title
    );
    assert_eq!(visual.debug_bounds("audio-event-trailing-1").unwrap(), seam);
}

#[gpui::test]
fn narrow_event_hides_its_label_until_zoomed_in(cx: &mut TestAppContext) {
    let (_files, mut visual, editor, clip) = open(cx);
    edit(
        &mut visual,
        &editor,
        clip,
        AudioEventEdit::Split { at: 960 },
    );
    assert!(visual.debug_bounds("audio-event-1").is_some());
    assert!(visual.debug_bounds("audio-event-1-active").is_none());
    assert!(visual.debug_bounds("audio-event-2-active").is_some());
    editor.update(&mut visual, |view, cx| {
        view.audio_detail.event.viewport = Some(crate::editor::viewport::Viewport {
            start: 0,
            length: 1920,
        });
        cx.notify();
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("audio-event-1-active").is_some());
}

#[gpui::test]
fn right_click_normalize_targets_only_the_clicked_event(cx: &mut TestAppContext) {
    let (files, mut visual, editor, clip) = open(cx);
    std::fs::write(files.root().join(".hex-project"), []).unwrap();
    editor.update(&mut visual, |v, _| {
        assert!(v.enqueue(Request::SaveNew(files.root().join("normalize.hex"))))
    });
    pump(&editor, &mut visual);
    edit(
        &mut visual,
        &editor,
        clip,
        AudioEventEdit::Split { at: 24000 },
    );
    let body = visual.debug_bounds("audio-events-waveform").unwrap();
    let at = point(body.left() + body.size.width * 0.125, body.top() + px(42.0));
    visual.simulate_mouse_down(at, MouseButton::Right, Modifiers::default());
    visual.simulate_mouse_up(at, MouseButton::Right, Modifiers::default());
    editor.read_with(&visual, |v, _| {
        assert_eq!(
            v.interaction.context_menu.as_ref().unwrap().items[0].label,
            "normalize"
        );
    });
    visual.simulate_keystrokes("enter");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        let target = v.state.as_ref().unwrap().project.clip(clip).unwrap();
        let events = target.audio_events();
        let asset = |index: usize| {
            events
                .retained_source(events.events[index].source)
                .unwrap()
                .clip
                .asset()
        };
        assert_ne!(asset(0), target.asset());
        assert_eq!(asset(1), target.asset());
        assert_eq!(events.events[0].gain.millidb(), 0, "{:?}", v.error);
        let file = v.state.as_ref().unwrap().project.asset(asset(0)).unwrap();
        assert_eq!(file.playback_frames(), 24000);
        assert!(file.path().is_file());
        assert_eq!(events.events[1].gain.millidb(), 0);
        assert_eq!(target.gain().millidb(), 0);
    });
}

#[gpui::test]
fn oversized_event_edits_keep_canonical_data_and_retire_refused_previews(cx: &mut TestAppContext) {
    let (files, mut visual, editor, clip) = open(cx);
    // A legacy looping placement plays from its short original without a large
    // derived buffer. An inner edit must refuse the over-budget materialization
    // before allocating it; this exercises an actual prepare-before-commit error.
    let length = (hex_engine::audio_transform::MAX_RETAINED_DERIVED_BYTES
        / std::mem::size_of::<hex_engine::Frame>()) as u64
        + 1;
    let path = files.root().join("refused-cut.hex");
    editor.update(&mut visual, |v, _| {
        assert!(v.enqueue(Request::SaveNew(path.clone())))
    });
    pump(&editor, &mut visual);
    let (mut snapshot, original_path) = editor.read_with(&visual, |v, _| {
        let project = &v.state.as_ref().unwrap().project;
        (
            project.snapshot(),
            project
                .asset(project.clip(clip).unwrap().asset())
                .unwrap()
                .path()
                .to_owned(),
        )
    });
    let original_bytes = std::fs::read(&original_path).unwrap();
    let mut changed = false;
    for track in &mut snapshot.tracks {
        let clips = match &mut track.content {
            hex_project::TrackContentSnapshot::Audio(clips) => clips,
            hex_project::TrackContentSnapshot::Hybrid { audio_clips, .. } => audio_clips,
            hex_project::TrackContentSnapshot::Instrument(_) => continue,
        };
        if let Some(target) = clips.iter_mut().find(|target| target.id == clip.value()) {
            target.start = 0;
            target.duration = length;
            target.looping = true;
            target.source_phase = 0;
            target.edit = None;
            target.fade = hex_project::ClipFade::neutral(length).unwrap();
            changed = true;
        }
    }
    assert!(changed);
    let seeded = hex_project::Project::from_snapshot(snapshot).unwrap();
    // Start from the real current writer, keeping every unrelated inventory.
    let mut document: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert!(document["project"]["tracks"][0]["audio_clips"].is_array());
    let stored = &mut document["project"]["tracks"][0]["audio_clips"][0];
    assert_eq!(stored["id"].as_u64(), Some(clip.value()));
    stored["start"] = 0.into();
    stored["duration"] = length.into();
    stored["looping"] = true.into();
    stored["source_phase"] = 0.into();
    assert!(stored["fade"].is_object());
    stored["fade"]["span"] = length.into();
    stored["fade"]["offset"] = 0.into();
    stored["fade"]["fade_in"] = 0.into();
    stored["fade"]["fade_out"] = 0.into();
    std::fs::write(&path, serde_json::to_vec(&document).unwrap()).unwrap();
    editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Open(path))));
    pump(&editor, &mut visual);
    editor.update(&mut visual, |v, cx| {
        assert_eq!(
            v.state.as_ref().unwrap().project.snapshot(),
            seeded.snapshot()
        );
        v.selected_track = Some(v.state.as_ref().unwrap().project.tracks()[0].id());
        v.selected_clip = Some(clip);
        v.audio_detail.clip_view_open = true;
        v.device_panel.active = false;
        cx.notify();
    });
    visual.run_until_parked();
    editor.update(&mut visual, |v, cx| {
        assert_eq!(v.event_context().unwrap().1.domain.clock.length(), length);
        v.audio_detail.event.viewport = Some(Viewport {
            start: 0,
            length: 96_000,
        });
        cx.notify();
    });
    visual.run_until_parked();
    select(&mut visual, 0.0, 0.125);
    visual.simulate_keystrokes("cmd-c");
    select(&mut visual, 0.125, 0.375);
    let before = editor.read_with(&visual, |v, _| {
        assert_eq!(
            v.audio_detail.event.clipboard.as_ref().unwrap().length,
            12_000
        );
        assert!(!v.state.as_ref().unwrap().can_undo);
        v.state.as_ref().unwrap().project.snapshot()
    });
    visual.simulate_keystrokes("cmd-x");
    let terminal = take_event_terminal(&mut visual, &editor, "cut");
    assert!(
        terminal.error.is_some(),
        "derived root must exceed its budget"
    );
    let error = format!("{:?}", terminal.error);
    // #4145 names the bounded transform domain and its recovery path.
    assert!(
        error.contains("support clips up to") && error.contains("trim or split the clip first"),
        "expected bounded transform-domain refusal: {error}"
    );
    for _ in 0..3 {
        repaint(&mut visual, &editor);
        editor.read_with(&visual, |v, _| {
            assert_eq!(
                v.audio_detail.event.clipboard.as_ref().unwrap().length,
                12_000
            );
            assert!(v.audio_detail.event.range.is_none());
            assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before);
        });
    }
    editor.update(&mut visual, |v, cx| {
        v.receive(terminal);
        cx.notify();
    });
    repaint(&mut visual, &editor);
    assert!(visual.debug_bounds("audio-event-time-selection").is_some());
    editor.read_with(&visual, |v, _| {
        assert_eq!(
            v.audio_detail.event.clipboard.as_ref().unwrap().length,
            12_000
        );
        assert_eq!(v.audio_detail.event.range, Some((12_000, 36_000)));
        assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before);
        assert!(
            !v.state.as_ref().unwrap().can_undo,
            "refusal adds no history"
        );
        assert!(v.error.is_some());
    });
    // The same oversized source refuses event gain during preparation. Its
    // released value remains displayed until the real terminal arrives.
    editor.update(&mut visual, |v, cx| {
        v.audio_detail.event.range = None;
        v.error = None;
        cx.notify();
    });
    repaint(&mut visual, &editor);
    let grip = visual.debug_bounds("audio-event-gain-1").unwrap().center();
    let moved = point(grip.x, grip.y + px(20.0));
    visual.simulate_mouse_down(
        grip,
        MouseButton::Left,
        Modifiers {
            alt: true,
            ..Modifiers::default()
        },
    );
    visual.simulate_mouse_move(moved, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(moved, MouseButton::Left, Modifiers::default());
    let terminal = take_event_terminal(&mut visual, &editor, "gain");
    assert!(terminal.error.is_some());
    for _ in 0..3 {
        repaint(&mut visual, &editor);
        assert!(visual.debug_bounds("audio-event-gain-value-1").is_some());
        editor.read_with(&visual, |v, _| {
            assert!(v.audio_detail.event.pending.is_some());
            assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before);
        });
    }
    editor.update(&mut visual, |v, cx| {
        v.receive(terminal);
        cx.notify();
    });
    repaint(&mut visual, &editor);
    editor.read_with(&visual, |v, _| {
        assert!(v.audio_detail.event.pending.is_none());
        assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before);
        assert!(!v.state.as_ref().unwrap().can_undo);
        assert!(v.error.is_some());
    });

    // The preview can read this viewport from the original source, while
    // canonical preparation must refuse materializing the entire edited root.
    editor.update(&mut visual, |v, _| {
        v.viewport = Some(Viewport::fit(96_000));
        v.error = None;
    });
    let canonical = repaint_fade_outlines(&mut visual, &editor, clip);
    focus_events(&mut visual);
    fade_key(&mut visual, true);
    let down = visual
        .debug_bounds("audio-event-fade-in-top-1")
        .unwrap()
        .center();
    let target = point(down.x + px(64.0), down.y);
    visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(target, MouseButton::Left, Modifiers::default());
    let held = repaint_fade_outlines(&mut visual, &editor, clip);
    assert_ne!(
        held.0, canonical.0,
        "held fade changes the Arrangement waveform"
    );
    assert_ne!(held.1, canonical.1, "held fade changes the event waveform");
    visual.simulate_mouse_up(target, MouseButton::Left, Modifiers::default());
    fade_key(&mut visual, false);
    let terminal = take_event_terminal(&mut visual, &editor, "fade");
    assert!(
        format!("{:?}", terminal.error).contains("trim or split the clip first"),
        "expected the canonical preparation refusal"
    );
    for _ in 0..2 {
        editor.read_with(&visual, |v, _| {
            assert!(v.audio_detail.event.pending.is_some())
        });
        assert_eq!(repaint_fade_outlines(&mut visual, &editor, clip), held);
    }
    editor.update(&mut visual, |v, cx| {
        v.receive(terminal);
        cx.notify();
    });
    assert_eq!(repaint_fade_outlines(&mut visual, &editor, clip), canonical);
    editor.read_with(&visual, |v, _| {
        assert!(v.audio_detail.event.pending.is_none());
        assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before);
        assert!(!v.state.as_ref().unwrap().can_undo);
    });
    assert_eq!(std::fs::read(original_path).unwrap(), original_bytes);
}

fn take_event_terminal(
    visual: &mut VisualTestContext,
    editor: &Entity<EditorView>,
    operation: &str,
) -> hex_session::service::Event {
    let deadline = crate::test_wait::hang_deadline();
    loop {
        if let Ok(event) = editor.read_with(visual, |v, _| v.service.try_event()) {
            if event.request_complete {
                return event;
            }
            editor.update(visual, |v, cx| {
                v.receive(event);
                cx.notify();
            });
        }
        assert!(
            std::time::Instant::now() < deadline,
            "real {operation} terminal"
        );
        std::thread::yield_now();
    }
}

fn refresh_fade_paint(visual: &mut VisualTestContext, editor: &Entity<EditorView>) {
    // Read newly painted outlines even when either view can reuse its geometry.
    editor.update(visual, |view, cx| {
        view.timeline_caches
            .waveform_geometry_cache
            .borrow_mut()
            .clear_paint_samples();
        view.audio_detail
            .waveform_geometry_cache
            .borrow_mut()
            .clear_paint_samples();
        cx.notify();
    });
    visual.update(|window, _| window.refresh());
    visual.run_until_parked();
}

fn repaint_fade_outlines(
    visual: &mut VisualTestContext,
    editor: &Entity<EditorView>,
    clip: ClipId,
) -> ([u64; 2], [u64; 2]) {
    refresh_fade_paint(visual, editor);
    let thumbnail =
        crate::editor::waveform_geometry::painted_clip_waveform_outline(editor, visual, clip);
    let bounds = visual.debug_bounds("audio-event-waveform-1").unwrap();
    let event = editor.read_with(visual, |view, _| {
        view.audio_detail
            .waveform_geometry_cache
            .borrow()
            .painted_waveforms()
            .iter()
            .rev()
            .find(|paint| paint.bounds == bounds)
            .expect("completed event waveform paint")
            .outline_fingerprint
    });
    (thumbnail, event)
}

pub(super) fn open(
    cx: &mut TestAppContext,
) -> (
    Arc<crate::editor::test_environment::Environment>,
    VisualTestContext,
    Entity<EditorView>,
    ClipId,
) {
    let fixture = upper_rail_owned_fixture(cx);
    open_fixture(cx, fixture)
}
pub(super) fn open_fixture(
    cx: &mut TestAppContext,
    (files, handle, editor): (
        Arc<crate::editor::test_environment::Environment>,
        gpui::AnyWindowHandle,
        Entity<EditorView>,
    ),
) -> (
    Arc<crate::editor::test_environment::Environment>,
    VisualTestContext,
    Entity<EditorView>,
    ClipId,
) {
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1280.0), px(800.0)));
    let clip = editor.update(&mut visual, |v, cx| {
        let track = &v.state.as_ref().unwrap().project.tracks()[0];
        let clip = track.clips()[0].id();
        v.selected_track = Some(track.id());
        v.selected_clip = Some(clip);
        v.audio_detail.clip_view_open = true;
        v.device_panel.active = false;
        cx.notify();
        clip
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("audio-events-waveform").is_some());
    (files, visual, editor, clip)
}
pub(super) fn edit(
    visual: &mut VisualTestContext,
    editor: &Entity<EditorView>,
    clip: ClipId,
    operation: AudioEventEdit,
) {
    editor.update(&mut *visual, |v, _| {
        assert!(v.enqueue(Request::Edit(Command::from(
            hex_project::ClipCommand::EditAudioEvents { clip, operation }
        ))))
    });
    pump(editor, visual);
}
fn select(visual: &mut VisualTestContext, from: f32, to: f32) {
    let b = visual.debug_bounds("audio-events-waveform").unwrap();
    // Paint blank ruler time below the distinct playback-start grab target.
    let down = point(b.left() + b.size.width * from, b.top() + px(16.0));
    let up = point(b.left() + b.size.width * to, down.y);
    visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    visual.simulate_mouse_move(up, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(up, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
}
fn repaint(visual: &mut VisualTestContext, editor: &Entity<EditorView>) {
    editor.update(&mut *visual, |_, cx| cx.notify());
    visual.run_until_parked();
}

fn render_state(v: &EditorView) -> Vec<hex_engine::Frame> {
    let state = v.state.as_ref().unwrap();
    let media = state
        .canonical_audio_source
        .as_ref()
        .unwrap()
        .required_sources()
        .map(|(id, binding)| {
            let hex_session::AudioSourceBinding::Resident(audio) = binding else {
                panic!("resident fixture")
            };
            (id, audio.clone())
        })
        .collect();
    let prepared = hex_engine::PreparedRevision::prepare_with_audio_transforms(
        &state.project,
        &media,
        Arc::new(hex_devices::SineTable::new()),
        None,
        &hex_engine::audio_transform::AudioTransformPreparation::default(),
    )
    .unwrap();
    let mut renderer = hex_engine::Renderer::new(prepared.arrangement());
    renderer.play();
    let mut pcm = vec![[0.0; 2]; 96_000];
    for chunk in pcm.chunks_mut(257) {
        renderer.render(chunk).unwrap();
    }
    pcm
}

#[gpui::test]
fn option_drag_marks_the_audio_a_duplicate_will_replace(cx: &mut TestAppContext) {
    let (_files, mut visual, editor, clip) = open(cx);
    edit(
        &mut visual,
        &editor,
        clip,
        AudioEventEdit::Split { at: 24000 },
    );
    editor.update(&mut visual, |v, _| {
        v.audio_detail.event.grid = SnapGrid::Off
    });
    let body = visual.debug_bounds("audio-events-waveform").unwrap();
    let down = point(body.left() + body.size.width * 0.125, body.top() + px(32.0));
    let up = point(body.left() + body.size.width * 0.625, down.y);
    let option = Modifiers {
        alt: true,
        ..Modifiers::default()
    };
    visual.simulate_mouse_down(down, MouseButton::Left, option);
    visual.simulate_mouse_move(up, MouseButton::Left, option);
    visual.run_until_parked();
    editor.read_with(&visual, |v, _| {
        assert!(matches!(
            v.audio_detail
                .event
                .gesture
                .as_ref()
                .and_then(|g| g.operation.as_ref()),
            Some(AudioEventEdit::Duplicate { .. })
        ))
    });
    assert!(
        visual.debug_bounds("audio-event-waveform-1").is_some(),
        "the source waveform must remain visible during a duplicate drag"
    );
    let accent = visual
        .debug_bounds("audio-event-overlap-0")
        .expect("duplicate concealed the audio that will be overwritten");
    assert!((accent.left() - (body.left() + body.size.width * 0.5)).abs() <= px(1.0));
    assert!((accent.size.width - body.size.width * 0.25).abs() <= px(1.0));
    visual.simulate_mouse_up(up, MouseButton::Left, option);
    repaint(&mut visual, &editor);
    assert_eq!(visual.debug_bounds("audio-event-overlap-0"), Some(accent));
    pump(&editor, &mut visual);
    assert!(visual.debug_bounds("audio-event-overlap-0").is_none());
    editor.read_with(&visual, |v, _| {
        let events = v
            .state
            .as_ref()
            .unwrap()
            .project
            .clip(clip)
            .unwrap()
            .audio_events();
        assert_eq!(events.events[0].id, 1);
        assert!(
            events
                .events
                .iter()
                .any(|e| e.id != 1 && e.source_start == 0 && e.length() == 24000)
        );
    });
}

#[gpui::test]
fn event_overlap_accent_covers_only_replaced_audio_and_survives_release(cx: &mut TestAppContext) {
    let (_files, mut visual, editor, clip) = open(cx);
    edit(
        &mut visual,
        &editor,
        clip,
        AudioEventEdit::Split { at: 48_000 },
    );
    editor.update(&mut visual, |v, _| {
        v.audio_detail.event.grid = SnapGrid::Off
    });
    let body = visual.debug_bounds("audio-events-waveform").unwrap();
    // The top five pixels now own event gain; move from the remaining rail.
    let down = point(body.left() + body.size.width * 0.125, body.top() + px(32.0));
    let up = point(body.left() + body.size.width * 0.375, down.y);
    visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(up, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    let overlap = visual
        .debug_bounds("audio-event-overlap-0")
        .expect("occupied replacement accent");
    assert!((overlap.left() - (body.left() + body.size.width * 0.5)).abs() <= px(1.0));
    assert!((overlap.size.width - body.size.width * 0.25).abs() <= px(1.0));
    let fill = visual.rendered_background("audio-event-overlap-0").unwrap();
    let before = editor.read_with(&visual, |v, _| {
        Arc::clone(&v.state.as_ref().unwrap().project)
    });
    visual.simulate_keystrokes("escape");
    visual.simulate_mouse_up(up, MouseButton::Left, Modifiers::default());
    repaint(&mut visual, &editor);
    assert!(visual.debug_bounds("audio-event-overlap-0").is_none());
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.state.as_ref().unwrap().project, before)
    });
    visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(up, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    assert_eq!(visual.debug_bounds("audio-event-overlap-0"), Some(overlap));
    visual.simulate_mouse_up(up, MouseButton::Left, Modifiers::default());
    for _ in 0..2 {
        repaint(&mut visual, &editor);
        assert_eq!(visual.debug_bounds("audio-event-overlap-0"), Some(overlap));
        assert_eq!(
            visual.rendered_background("audio-event-overlap-0"),
            Some(fill)
        );
    }
    pump(&editor, &mut visual);
    assert!(visual.debug_bounds("audio-event-overlap-0").is_none());
    assert!(visual.debug_bounds("audio-event-1").is_some());
}

#[gpui::test]
fn resampled_source_range_paste_matches_normalized_pcm_offsets(cx: &mut TestAppContext) {
    let (files, mut visual, editor, _) = open(cx);
    let (old_track, path) = editor.read_with(&visual, |v, _| {
        let p = &v.state.as_ref().unwrap().project;
        (
            p.tracks()[0].id(),
            p.assets().next().unwrap().path().to_owned(),
        )
    });
    let mut wav = std::fs::read(path).unwrap();
    wav.truncate(44 + 48_000 * 2);
    wav[4..8].copy_from_slice(&(36 + 48_000_u32 * 2).to_le_bytes());
    wav[24..28].copy_from_slice(&24_000_u32.to_le_bytes());
    wav[28..32].copy_from_slice(&48_000_u32.to_le_bytes());
    wav[40..44].copy_from_slice(&(48_000_u32 * 2).to_le_bytes());
    for (i, sample) in wav[44..].chunks_exact_mut(2).enumerate() {
        sample.copy_from_slice(&(((i % 101) as i16 - 50) * 128).to_le_bytes());
    }
    let path = files.root().join("source-24k.wav");
    std::fs::write(&path, &wav).unwrap();
    editor.update(&mut visual, |v, _| {
        assert!(v.enqueue(Request::Import(path.clone())))
    });
    pump(&editor, &mut visual);
    editor.update(&mut visual, |v, _| {
        assert!(v.enqueue(Request::Edit(Command::from(
            hex_project::TrackCommand::Mute {
                track: old_track,
                muted: true
            }
        ))))
    });
    pump(&editor, &mut visual);
    editor.update(&mut visual, |v, cx| {
        let p = &v.state.as_ref().unwrap().project;
        let track = p.tracks().last().unwrap();
        let clip = &track.clips()[0];
        let asset = p.asset(clip.asset()).unwrap();
        assert_eq!(asset.source_sample_rate(), 24_000);
        assert_eq!(asset.playback_frames(), 96_000);
        v.selected_track = Some(track.id());
        v.selected_clip = Some(clip.id());
        v.device_panel.active = false;
        cx.notify();
    });
    visual.run_until_parked();
    let baseline = editor.read_with(&visual, |v, _| render_state(v));
    select(&mut visual, 0.125, 0.375);
    visual.simulate_keystrokes("cmd-c");
    select(&mut visual, 0.375, 0.375);
    visual.simulate_keystrokes("cmd-v");
    repaint(&mut visual, &editor);
    editor.read_with(&visual, |v, _| {
        assert!(
            v.audio_detail
                .event
                .pending
                .as_ref()
                .unwrap()
                .waveform
                .is_some()
        )
    });
    pump(&editor, &mut visual);
    let mut expected = baseline.clone();
    expected[36_000..60_000].copy_from_slice(&baseline[12_000..36_000]);
    editor.read_with(&visual, |v, _| assert_eq!(render_state(v), expected));
    assert_eq!(std::fs::read(path).unwrap(), wav);
}

#[gpui::test]
fn duplicate_partial_range_with_gaps_retains_destination_through_real_ack_and_repeats(
    cx: &mut TestAppContext,
) {
    let (_files, mut visual, editor, clip) = open(cx);
    edit(
        &mut visual,
        &editor,
        clip,
        AudioEventEdit::Delete {
            start: 24_000,
            end: 48_000,
        },
    );
    select(&mut visual, 0.125, 0.375);
    let before = editor.read_with(&visual, |v, _| {
        Arc::clone(&v.state.as_ref().unwrap().project)
    });
    let source = visual.debug_bounds("audio-event-time-selection").unwrap();
    visual.simulate_keystrokes("cmd-d");
    repaint(&mut visual, &editor);
    let destination = visual.debug_bounds("audio-event-time-selection").unwrap();
    assert!(
        destination.left() > source.right() - px(1.0),
        "duplicate selects the destination"
    );
    let fill = visual.rendered_background("audio-event-time-selection");
    assert!(fill.is_some());
    for _ in 0..2 {
        repaint(&mut visual, &editor);
        assert_eq!(
            visual.debug_bounds("audio-event-time-selection"),
            Some(destination)
        );
        assert_eq!(
            visual.rendered_background("audio-event-time-selection"),
            fill
        );
        editor.read_with(&visual, |v, _| {
            assert_eq!(v.state.as_ref().unwrap().project, before)
        });
    }
    pump(&editor, &mut visual);
    assert_eq!(
        visual.debug_bounds("audio-event-time-selection"),
        Some(destination)
    );
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.audio_detail.event.range, Some((36_000, 60_000)));
        let events = v
            .state
            .as_ref()
            .unwrap()
            .project
            .clip(clip)
            .unwrap()
            .audio_events();
        assert_eq!(
            events
                .events
                .iter()
                .map(|e| (e.start, e.end, e.source_start))
                .collect::<Vec<_>>(),
            [
                (0, 24_000, 0),
                (36_000, 48_000, 12_000),
                (60_000, 96_000, 60_000)
            ]
        );
    });
    let once = editor.read_with(&visual, |v, _| {
        Arc::clone(&v.state.as_ref().unwrap().project)
    });
    visual.simulate_keystrokes("cmd-d");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.audio_detail.event.range, Some((60_000, 84_000)))
    });
    visual.simulate_keystrokes("cmd-z");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.state.as_ref().unwrap().project, once)
    });
    visual.simulate_keystrokes("cmd-z");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.state.as_ref().unwrap().project, before)
    });
    visual.simulate_keystrokes("cmd-shift-z");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.state.as_ref().unwrap().project, once)
    });
}

#[gpui::test]
fn released_event_leading_trim_keeps_details_until_ack(cx: &mut TestAppContext) {
    check_trim_release(cx, true, false);
}

#[gpui::test]
fn released_event_trailing_trim_keeps_details_until_ack(cx: &mut TestAppContext) {
    check_trim_release(cx, false, false);
}

#[gpui::test]
fn released_event_leading_trim_outside_keeps_details_until_ack(cx: &mut TestAppContext) {
    check_trim_release(cx, true, true);
}

#[gpui::test]
fn released_event_trailing_trim_outside_keeps_details_until_ack(cx: &mut TestAppContext) {
    check_trim_release(cx, false, true);
}

fn check_trim_release(cx: &mut TestAppContext, leading: bool, outside: bool) {
    let (_files, mut visual, editor, clip) = open(cx);
    edit(
        &mut visual,
        &editor,
        clip,
        AudioEventEdit::Split { at: 48_000 },
    );
    let before = editor.read_with(&visual, |v, _| {
        Arc::clone(&v.state.as_ref().unwrap().project)
    });
    editor.update(&mut visual, |v, _| {
        v.audio_detail.event.grid = SnapGrid::Off
    });
    let b = visual.debug_bounds("audio-events-waveform").unwrap();
    // Trim the shared seam inward, retaining a visible gap and both events.
    let down = point(
        b.left() + b.size.width * 0.5 + px(if leading { 1.0 } else { -1.0 }),
        b.top() + px(26.0),
    );
    let up = point(
        b.left() + b.size.width * if leading { 0.625 } else { 0.375 },
        down.y,
    );
    visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(up, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    let selector = if leading {
        "audio-event-2"
    } else {
        "audio-event-1"
    };
    let waveform = if leading {
        "audio-event-waveform-2"
    } else {
        "audio-event-waveform-1"
    };
    let held = visual.debug_bounds(selector).unwrap();
    let wave = visual.debug_bounds(waveform).unwrap();
    let fill = visual.rendered_background(selector).unwrap();
    let panel = visual.debug_bounds("arrangement-audio-controls").unwrap();
    let (operation, detail, selected, viewport) = editor.read_with(&visual, |v, _| {
        let gesture = v.audio_detail.event.gesture.as_ref().unwrap();
        assert!(matches!(gesture.kind, Kind::Leading(_) | Kind::Trailing(_)));
        (
            gesture.operation.clone().unwrap(),
            v.detail_audio_clip_data(),
            v.audio_detail.event.selected,
            v.audio_detail.event.viewport,
        )
    });
    assert!(matches!(operation, AudioEventEdit::Trim { .. }));
    let released = if outside {
        point(up.x, b.bottom() + px(8.0))
    } else {
        up
    };
    visual.simulate_mouse_up(released, MouseButton::Left, Modifiers::default());
    for _ in 0..2 {
        repaint(&mut visual, &editor);
        assert_eq!(visual.debug_bounds(selector), Some(held));
        assert_eq!(visual.debug_bounds(waveform), Some(wave));
        assert_eq!(visual.rendered_background(selector), Some(fill));
        assert_eq!(
            visual.debug_bounds("arrangement-audio-controls"),
            Some(panel)
        );
        editor.read_with(&visual, |v, _| {
            assert!(v.audio_detail.event.gesture.is_none());
            assert!(v.audio_detail.event.pending.is_some());
            assert_eq!(v.audio_detail.event.selected, selected);
            assert_eq!(v.audio_detail.event.viewport, viewport);
            assert_eq!(v.detail_audio_clip_data(), detail);
            assert_eq!(v.state.as_ref().unwrap().project, before);
        });
    }
    let mut expected = hex_project::Editor::new((*before).clone(), 8).unwrap();
    expected
        .execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
            clip,
            operation,
        }))
        .unwrap();
    pump(&editor, &mut visual);
    assert_eq!(visual.debug_bounds(selector), Some(held));
    assert_eq!(visual.debug_bounds(waveform), Some(wave));
    editor.read_with(&visual, |v, _| {
        assert!(v.audio_detail.event.pending.is_none());
        assert_eq!(
            v.state.as_ref().unwrap().project.as_ref(),
            expected.project()
        );
    });
    visual.simulate_keystrokes("cmd-z");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.state.as_ref().unwrap().project, before)
    });
    visual.simulate_keystrokes("cmd-shift-z");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        assert_eq!(
            v.state.as_ref().unwrap().project.as_ref(),
            expected.project()
        );
    });
}

#[gpui::test]
fn released_event_move_keeps_completed_paint_until_its_real_worker_terminal(
    cx: &mut TestAppContext,
) {
    check_event_move_release(cx, false);
}

#[gpui::test]
fn released_event_move_outside_keeps_completed_paint_until_its_real_worker_terminal(
    cx: &mut TestAppContext,
) {
    check_event_move_release(cx, true);
}

fn check_event_move_release(cx: &mut TestAppContext, outside: bool) {
    let (_files, mut visual, editor, clip) = open(cx);
    editor.update(&mut visual, |v, _| {
        assert!(v.enqueue(Request::Edit(Command::from(
            hex_project::ClipCommand::DuplicateClip(clip)
        ))))
    });
    pump(&editor, &mut visual);
    let other = editor.read_with(&visual, |v, _| {
        v.state.as_ref().unwrap().project.tracks()[0]
            .clips()
            .iter()
            .find(|c| c.id() != clip)
            .unwrap()
            .id()
    });
    let name = |id: ClipId| {
        Box::leak(format!("clip-name-{}", id.value()).into_boxed_str()) as &'static str
    };
    let original = visual.debug_bounds(name(clip)).unwrap().center();
    visual.simulate_click(original, Modifiers::default());
    visual.run_until_parked();
    edit(
        &mut visual,
        &editor,
        clip,
        AudioEventEdit::Split { at: 24_000 },
    );
    let before = editor.read_with(&visual, |v, _| {
        Arc::clone(&v.state.as_ref().unwrap().project)
    });
    let b = visual.debug_bounds("audio-events-waveform").unwrap();
    let down = point(b.left() + b.size.width * 0.125, b.top() + px(32.0));
    let up = point(b.left() + b.size.width * 0.5, down.y);
    visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(up, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    let held = visual.debug_bounds("audio-event-1").unwrap();
    let fill = visual.rendered_background("audio-event-1");
    assert!(fill.is_some());
    let released = if outside {
        point(up.x, b.bottom() + px(8.0))
    } else {
        up
    };
    visual.simulate_mouse_up(released, MouseButton::Left, Modifiers::default());
    for _ in 0..2 {
        repaint(&mut visual, &editor);
        assert_eq!(
            visual.debug_bounds("audio-event-1"),
            Some(held),
            "release keeps frozen geometry"
        );
        assert_eq!(visual.rendered_background("audio-event-1"), fill);
        editor.read_with(&visual, |v, _| {
            assert_eq!(v.state.as_ref().unwrap().project, before)
        });
    }
    let lane = editor.read_with(&visual, |v, _| {
        v.timeline_caches.drag_lanes[&v.selected_track.unwrap()]
    });
    let empty = point(
        px(lane.left + lane.width * 0.95),
        px(lane.top + lane.height * 0.75),
    );
    visual.simulate_click(empty, Modifiers::default());
    visual.run_until_parked();
    assert!(visual.debug_bounds("audio-events-waveform").is_none());
    editor.read_with(&visual, |v, _| {
        assert!(v.audio_detail.event.pending.is_some())
    });
    let original_header = visual.debug_bounds(name(clip)).unwrap().center();
    visual.simulate_click(original_header, Modifiers::default());
    visual.run_until_parked();
    assert_eq!(visual.debug_bounds("audio-event-1"), Some(held));
    let other_header = visual.debug_bounds(name(other)).unwrap().center();
    visual.simulate_click(other_header, Modifiers::default());
    visual.run_until_parked();
    assert!(
        visual.debug_bounds("audio-event-1").unwrap().size.width > held.size.width * 2.0,
        "foreign clip does not paint pending geometry"
    );
    let original_header = visual.debug_bounds(name(clip)).unwrap().center();
    visual.simulate_click(original_header, Modifiers::default());
    visual.run_until_parked();
    assert_eq!(
        visual.debug_bounds("audio-event-1"),
        Some(held),
        "returning inspector recovers pending paint"
    );
    editor.update(&mut visual, |v, cx| {
        v.audio_detail.clip_view_open = false;
        cx.notify();
    });
    visual.run_until_parked();
    editor.update(&mut visual, |v, cx| {
        v.audio_detail.clip_view_open = true;
        cx.notify();
    });
    visual.run_until_parked();
    assert_eq!(visual.debug_bounds("audio-event-1"), Some(held));
    visual.simulate_keystrokes("escape");
    repaint(&mut visual, &editor);
    assert_eq!(visual.debug_bounds("audio-event-1"), Some(held));
    pump(&editor, &mut visual);
    assert_eq!(visual.debug_bounds("audio-event-1"), Some(held));
    editor.read_with(&visual, |v, _| {
        assert_ne!(v.state.as_ref().unwrap().project, before)
    });
}

#[gpui::test]
fn cut_publishes_clipboard_on_ack_and_paste_survives_save_reopen_with_original_media(
    cx: &mut TestAppContext,
) {
    let (files, mut visual, editor, clip) = open(cx);
    let original_path = editor.read_with(&visual, |v, _| {
        v.state
            .as_ref()
            .unwrap()
            .project
            .assets()
            .next()
            .unwrap()
            .path()
            .to_owned()
    });
    let original_bytes = std::fs::read(&original_path).unwrap();
    select(&mut visual, 0.0, 0.125);
    visual.simulate_keystrokes("cmd-c");
    select(&mut visual, 0.125, 0.375);
    visual.simulate_keystrokes("cmd-x");
    repaint(&mut visual, &editor);
    editor.read_with(&visual, |v, _| {
        assert_eq!(
            v.audio_detail.event.clipboard.as_ref().unwrap().length,
            12_000,
            "cut does not publish before its terminal"
        )
    });
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        assert_eq!(
            v.audio_detail.event.clipboard.as_ref().unwrap().length,
            24_000
        )
    });
    let cut = editor.read_with(&visual, |v, _| {
        Arc::clone(&v.state.as_ref().unwrap().project)
    });
    select(&mut visual, 0.625, 0.625);
    visual.simulate_keystrokes("cmd-v");
    repaint(&mut visual, &editor);
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.audio_detail.event.range, Some((60_000, 84_000)));
        assert_eq!(v.state.as_ref().unwrap().project, cut);
    });
    editor.read_with(&visual, |v, _| {
        let waveform = &v
            .audio_detail
            .event
            .pending
            .as_ref()
            .unwrap()
            .waveform
            .as_ref()
            .unwrap()
            .waveform;
        assert_eq!(waveform.source_frames(), 24_000);
        assert!(waveform.bins().len() <= 4_096);
        assert_eq!(
            waveform.peaks_for_frames(0, 24_000),
            Some(
                [hex_session::CachedPeak {
                    min: 0.25,
                    max: 0.25
                }; 2]
            )
        );
    });
    let pasted_event = editor.read_with(&visual, |v, _| {
        v.audio_detail
            .event
            .pending
            .as_ref()
            .unwrap()
            .preview
            .events
            .iter()
            .find(|e| e.start == 60_000 && e.source_start == 12_000)
            .unwrap()
            .id
    });
    let waveform = Box::leak(format!("audio-event-waveform-{pasted_event}").into_boxed_str());
    assert!(
        visual.debug_bounds(waveform).is_some(),
        "pasted cut material has a waveform before ACK"
    );
    pump(&editor, &mut visual);
    let pasted = editor.read_with(&visual, |v, _| {
        Arc::clone(&v.state.as_ref().unwrap().project)
    });
    editor.read_with(&visual, |v, _| {
        let mut expected = vec![[0.25; 2]; 96_000];
        expected[12_000..36_000].fill([0.0; 2]);
        assert_eq!(
            render_state(v),
            expected,
            "literal PCM keeps the cut gap and pasted source"
        );
    });
    let saved = files.root().join("audio-event-workflow.hex");
    editor.update(&mut visual, |v, _| {
        assert!(v.enqueue(Request::SaveNew(saved.clone())))
    });
    pump(&editor, &mut visual);
    editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Open(saved))));
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        assert_eq!(
            v.state.as_ref().unwrap().project,
            pasted,
            "complete project and media references reopen"
        )
    });
    assert_eq!(
        std::fs::read(original_path).unwrap(),
        original_bytes,
        "source PCM file is preserved"
    );
    assert!(pasted.clip(clip).is_some());
}

#[gpui::test]
fn held_f_shows_event_fade_controls_without_outer_clip_edits(cx: &mut TestAppContext) {
    let (_files, mut visual, editor, _) = open(cx);
    let bounds = visual.debug_bounds("audio-events-waveform").unwrap();
    let click = point(bounds.center().x, bounds.bottom() - px(12.0));
    visual.simulate_mouse_down(click, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(click, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    let before = editor.read_with(&visual, |v, _| v.state.as_ref().unwrap().project.snapshot());
    assert!(visual.debug_bounds("audio-event-fade-in-top-1").is_none());
    visual.simulate_event(gpui::KeyDownEvent {
        keystroke: gpui::Keystroke::parse("f").unwrap(),
        is_held: false,
    });
    visual.run_until_parked();
    assert!(
        visual.debug_bounds("audio-event-fade-in-top-1").is_some(),
        "held F must expose the real event fade-in control"
    );
    assert!(
        visual.debug_bounds("audio-event-fade-out-top-1").is_some(),
        "held F must expose the real event fade-out control"
    );
    visual.simulate_event(gpui::KeyUpEvent {
        keystroke: gpui::Keystroke::parse("f").unwrap(),
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("audio-event-fade-in-top-1").is_none());
    assert!(visual.debug_bounds("audio-event-fade-out-top-1").is_none());
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before);
        assert!(v.test_probes.last_enqueued_edit.is_none());
    });
}

fn fade_key(visual: &mut VisualTestContext, down: bool) {
    let key = gpui::Keystroke::parse("f").unwrap();
    if down {
        visual.simulate_event(gpui::KeyDownEvent {
            keystroke: key,
            is_held: false,
        });
    } else {
        visual.simulate_event(gpui::KeyUpEvent { keystroke: key });
    }
    visual.run_until_parked();
}
fn focus_events(visual: &mut VisualTestContext) {
    let bounds = visual.debug_bounds("audio-events-waveform").unwrap();
    let at = point(bounds.center().x, bounds.bottom() - px(12.0));
    visual.simulate_mouse_down(at, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(at, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
}
#[gpui::test]
fn whole_event_duplicate_key_selects_each_independent_copy(cx: &mut TestAppContext) {
    let (_files, mut visual, editor, clip) = open(cx);
    focus_events(&mut visual);
    editor.update(&mut visual, |view, _| {
        view.audio_detail.event.range = None;
        view.audio_detail.event.selected = Some(1);
    });
    let before = editor.read_with(&visual, |view, _| {
        view.state.as_ref().unwrap().project.clone()
    });
    let length = before.clip(clip).unwrap().duration();
    for expected_id in [2, 3] {
        visual.simulate_keystrokes("d");
        pump(&editor, &mut visual);
        editor.read_with(&visual, |view, _| {
            let project = &view.state.as_ref().unwrap().project;
            let current = project.clip(clip).unwrap();
            let events = current.audio_events();
            assert_eq!(events.events.len(), expected_id as usize);
            assert_eq!(current.duration(), length);
            assert_eq!(view.audio_detail.event.selected, Some(expected_id));
            for (index, event) in events.events.iter().enumerate() {
                assert_eq!(event.id, index as u64 + 1);
                assert_eq!(
                    (event.start, event.end),
                    (index as u64 * length, (index as u64 + 1) * length)
                );
                assert_eq!(event.source_start, 0);
            }
        });
    }
}

#[gpui::test]
fn cmd_d_on_an_empty_range_preserves_the_following_event(cx: &mut TestAppContext) {
    let (_files, mut visual, editor, clip) = open(cx);
    edit(
        &mut visual,
        &editor,
        clip,
        AudioEventEdit::Delete {
            start: 24_000,
            end: 36_000,
        },
    );
    focus_events(&mut visual);
    let before = editor.update(&mut visual, |view, _| {
        view.audio_detail.event.selected = None;
        view.audio_detail.event.range = Some((24_000, 36_000));
        view.state.as_ref().unwrap().project.clone()
    });
    visual.simulate_keystrokes("cmd-d");
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert!(view.audio_detail.event.pending.is_none());
        let project = &view.state.as_ref().unwrap().project;
        assert_eq!(
            project.clip(clip).unwrap().audio_events(),
            before.clip(clip).unwrap().audio_events()
        );
        assert_eq!(view.audio_detail.event.range, Some((24_000, 36_000)));
        assert!(view.error.is_some());
    });
}

#[gpui::test]
fn d_duplicates_selected_audio_event_range_and_chains_past_container_end(cx: &mut TestAppContext) {
    let (_files, mut visual, editor, clip) = open(cx);
    edit(
        &mut visual,
        &editor,
        clip,
        AudioEventEdit::Split { at: 24_000 },
    );
    edit(
        &mut visual,
        &editor,
        clip,
        AudioEventEdit::Delete {
            start: 24_000,
            end: 36_000,
        },
    );
    focus_events(&mut visual);
    editor.update(&mut visual, |view, _| {
        view.audio_detail.event.selected = None;
        view.audio_detail.event.range = Some((0, 48_000));
    });
    visual.simulate_keystrokes("d");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        assert!(view.error.is_none(), "{:?}", view.error);
        let events = view
            .state
            .as_ref()
            .unwrap()
            .project
            .clip(clip)
            .unwrap()
            .audio_events();
        let spans: Vec<_> = events
            .events
            .iter()
            .map(|e| (e.start, e.end, e.source_start))
            .collect();
        assert_eq!(
            spans,
            [
                (0, 24_000, 0),
                (36_000, 48_000, 36_000),
                (48_000, 72_000, 0),
                (84_000, 96_000, 36_000)
            ]
        );
        assert_eq!(view.audio_detail.event.range, Some((48_000, 96_000)));
        assert!(view.audio_detail.event.selected.is_none());
    });
    // Pressing `d` again chains past the original clip end without moving the clip window.
    visual.simulate_keystrokes("d");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        assert!(view.error.is_none(), "{:?}", view.error);
        let current = view.state.as_ref().unwrap().project.clip(clip).unwrap();
        assert_eq!(current.duration(), 96_000);
        assert_eq!(view.audio_detail.event.range, Some((96_000, 144_000)));
        let events = current.audio_events();
        let spans: Vec<_> = events
            .events
            .iter()
            .map(|e| (e.start, e.end, e.source_start))
            .collect();
        assert_eq!(
            spans,
            [
                (0, 24_000, 0),
                (36_000, 48_000, 36_000),
                (48_000, 72_000, 0),
                (84_000, 96_000, 36_000),
                (96_000, 120_000, 0),
                (132_000, 144_000, 36_000),
            ]
        );
    });
}

#[gpui::test]
fn invalid_final_event_move_discards_the_earlier_gap_preview(cx: &mut TestAppContext) {
    let (_files, mut visual, editor, clip) = open(cx);
    let first = hex_project::AudioEvents::identity(96000).events[0];
    let row = |start, end| hex_project::AudioEvent {
        start,
        end,
        source_start: start,
        ..first
    };
    let mut rows = vec![row(0, 4000), row(16000, 32000)];
    rows.extend((0..1022).map(|i| row(48000 + i * 32, 48016 + i * 32)));
    editor.update(&mut visual, |v, _| {
        v.audio_detail.event.viewport = Some(Viewport {
            start: 0,
            length: 32000,
        });
    });
    edit(
        &mut visual,
        &editor,
        clip,
        AudioEventEdit::Paste {
            at: 0,
            length: 96000,
            events: rows,
        },
    );
    let (id, original) = editor.update(&mut visual, |v, cx| {
        let project = Arc::clone(&v.state.as_ref().unwrap().project);
        let id = project.clip(clip).unwrap().audio_events().events[0].id;
        assert!(
            v.placement_preview(&AudioEventEdit::Place {
                event: id,
                start: 8000
            })
            .is_some()
        );
        assert!(
            v.placement_preview(&AudioEventEdit::Place {
                event: id,
                start: 20000
            })
            .is_none()
        );
        v.audio_detail.event.grid = SnapGrid::Off;
        v.audio_detail.event.viewport = Some(Viewport {
            start: 0,
            length: 32000,
        });
        cx.notify();
        (id, project)
    });
    visual.run_until_parked();
    let lane = visual.debug_bounds("audio-events-waveform").unwrap();
    assert_eq!(id, 2);
    let event = visual.debug_bounds("audio-event-2").unwrap();
    let down = point(event.center().x, event.top() + px(8.0));
    let gap = point(down.x + lane.size.width * 0.25, down.y);
    let invalid = point(down.x + lane.size.width * 0.625, down.y);
    let plain = Modifiers::default();
    visual.simulate_mouse_down(down, MouseButton::Left, plain);
    visual.simulate_mouse_move(gap, Some(MouseButton::Left), plain);
    editor.read_with(&visual, |v, _| {
        assert!(
            v.audio_detail
                .event
                .gesture
                .as_ref()
                .unwrap()
                .placement
                .is_some()
        )
    });
    visual.simulate_mouse_up(invalid, MouseButton::Left, plain);
    editor.read_with(&visual, |v, _| {
        assert!(
            v.audio_detail.event.pending.is_none(),
            "invalid drop committed the earlier gap"
        )
    });
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.state.as_ref().unwrap().project, original)
    });
}

#[gpui::test]
fn option_drag_copies_audio_with_exact_release_history_and_saved_source(cx: &mut TestAppContext) {
    use hex_project::{AudioEventFade, ClipFade, ClipGain};

    let (files, mut visual, editor, clip) = open(cx);
    let length = editor.read_with(&visual, |view, _| {
        view.state
            .as_ref()
            .unwrap()
            .project
            .clip(clip)
            .unwrap()
            .duration()
    });
    let span = length / 4;
    for operation in [
        AudioEventEdit::Delete {
            start: span,
            end: length,
        },
        AudioEventEdit::SetGain {
            event: 1,
            gain: ClipGain::new(-4500).unwrap(),
        },
        AudioEventEdit::SetFade {
            event: 1,
            fade: Some(AudioEventFade::new(0, ClipFade::new(span, 0, 20, 20).unwrap()).unwrap()),
        },
    ] {
        edit(&mut visual, &editor, clip, operation);
    }
    editor.update(&mut visual, |view, cx| {
        view.audio_detail.event.grid = SnapGrid::Off;
        cx.notify();
    });
    visual.run_until_parked();
    let (before, pcm, source_path) = editor.read_with(&visual, |view, _| {
        let project = &view.state.as_ref().unwrap().project;
        let audio = project.clip(clip).unwrap();
        (
            project.clone(),
            render_accepted_event(view, clip),
            project.asset(audio.asset()).unwrap().path().to_owned(),
        )
    });
    let source_bytes = std::fs::read(&source_path).unwrap();
    let lane = visual.debug_bounds("audio-events-waveform").unwrap();
    let original = visual.debug_bounds("audio-event-1").unwrap();
    let down = point(original.center().x, original.top() + px(8.0));
    let destination = point(down.x + lane.size.width * 0.5, down.y);
    let option = Modifiers {
        alt: true,
        ..Modifiers::default()
    };

    // Revisiting an overlapping drop invalidates the earlier valid preview.
    visual.simulate_mouse_down(down, MouseButton::Left, option);
    visual.simulate_mouse_move(destination, Some(MouseButton::Left), option);
    visual.run_until_parked();
    assert!(visual.debug_bounds("audio-event-2").is_some());
    let overlap = point(down.x + px(8.0), down.y);
    visual.simulate_mouse_move(overlap, Some(MouseButton::Left), option);
    visual.simulate_mouse_up(overlap, MouseButton::Left, option);
    visual.run_until_parked();
    assert!(visual.debug_bounds("audio-event-2").is_none());
    editor.read_with(&visual, |view, _| {
        assert!(!view.edit_pending());
        assert_eq!(view.state.as_ref().unwrap().project, before);
    });

    let plain = Modifiers::default();
    // The mouse-up flags are authoritative even without an intervening move.
    visual.simulate_mouse_down(down, MouseButton::Left, option);
    visual.simulate_mouse_move(destination, Some(MouseButton::Left), option);
    visual.simulate_mouse_up(destination, MouseButton::Left, plain);
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        let events = view
            .state
            .as_ref()
            .unwrap()
            .project
            .clip(clip)
            .unwrap()
            .audio_events();
        assert_eq!(events.events.len(), 1);
        assert!(events.events[0].start > 0);
    });
    editor.update(&mut visual, |view, _| assert!(view.enqueue(Request::Undo)));
    pump(&editor, &mut visual);
    assert_eq!(visual.debug_bounds("audio-event-1"), Some(original));

    visual.simulate_mouse_down(down, MouseButton::Left, plain);
    visual.simulate_mouse_move(destination, Some(MouseButton::Left), plain);
    visual.run_until_parked();
    let moved = visual.debug_bounds("audio-event-1").unwrap();
    assert_ne!(moved, original);
    for modifiers in [option, plain, option] {
        visual.simulate_modifiers_change(modifiers);
        visual.run_until_parked();
        if modifiers.alt {
            assert_eq!(
                visual.rendered_cursor_style(),
                Some(gpui::CursorStyle::DragCopy)
            );
            assert_eq!(visual.debug_bounds("audio-event-1"), Some(original));
            assert_eq!(visual.debug_bounds("audio-event-2"), Some(moved));
        } else {
            assert_eq!(
                visual.rendered_cursor_style(),
                Some(gpui::CursorStyle::OpenHand)
            );
            assert_eq!(visual.debug_bounds("audio-event-1"), Some(moved));
            assert!(visual.debug_bounds("audio-event-2").is_none());
        }
    }
    let held = visual.debug_bounds("audio-event-2").unwrap();
    assert_eq!(visual.debug_bounds("audio-event-1"), Some(original));
    assert!(visual.debug_bounds("audio-event-waveform-2").is_some());
    visual.simulate_mouse_up(destination, MouseButton::Left, option);
    repaint(&mut visual, &editor);
    assert_eq!(visual.debug_bounds("audio-event-2"), Some(held));
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.state.as_ref().unwrap().project, before)
    });
    pump(&editor, &mut visual);
    assert_eq!(visual.debug_bounds("audio-event-2"), Some(held));
    let after = editor.read_with(&visual, |view, _| {
        let state = view.state.as_ref().unwrap();
        let events = state.project.clip(clip).unwrap().audio_events();
        let source = events.events[0];
        let copy = events.events[1];
        assert_eq!(view.audio_detail.event.selected, Some(copy.id));
        assert_eq!(
            (
                copy.source,
                copy.source_start,
                copy.length(),
                copy.gain,
                copy.fade
            ),
            (
                source.source,
                source.source_start,
                source.length(),
                source.gain,
                source.fade
            )
        );
        let rendered = render_accepted_event(view, clip);
        assert_eq!(&rendered[..span as usize], &pcm[..span as usize]);
        assert_eq!(
            &rendered[copy.start as usize..copy.end as usize],
            &pcm[..span as usize]
        );
        state.project.clone()
    });
    for (request, expected) in [(Request::Undo, before), (Request::Redo, after.clone())] {
        editor.update(&mut visual, |view, _| assert!(view.enqueue(request)));
        pump(&editor, &mut visual);
        editor.read_with(&visual, |view, _| {
            assert_eq!(view.state.as_ref().unwrap().project, expected)
        });
    }
    let path = files.root().join("event-option-copy.hex");
    for request in [Request::SaveNew(path.clone()), Request::Open(path)] {
        editor.update(&mut visual, |view, _| assert!(view.enqueue(request)));
        pump(&editor, &mut visual);
    }
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.state.as_ref().unwrap().project, after)
    });
    assert_eq!(std::fs::read(source_path).unwrap(), source_bytes);
}

#[gpui::test]
fn event_content_hover_reveals_only_its_fade_handles_and_preserves_capture(
    cx: &mut TestAppContext,
) {
    let (_files, mut visual, editor, clip) = open(cx);
    let length = editor.read_with(&visual, |view, _| {
        view.state
            .as_ref()
            .unwrap()
            .project
            .clip(clip)
            .unwrap()
            .duration()
    });
    edit(
        &mut visual,
        &editor,
        clip,
        AudioEventEdit::Split { at: length / 2 },
    );
    let first = visual.debug_bounds("audio-event-1").unwrap();
    let second = visual.debug_bounds("audio-event-2").unwrap();
    let first_handle = "audio-event-fade-in-top-1";
    let second_handle = "audio-event-fade-in-top-2";

    visual.simulate_mouse_move(
        point(first.center().x, first.top() + px(3.0)),
        None,
        Modifiers::default(),
    );
    visual.run_until_parked();
    assert!(visual.debug_bounds(first_handle).is_none());

    visual.simulate_mouse_move(first.center(), None, Modifiers::default());
    visual.run_until_parked();
    let handle = visual
        .debug_bounds(first_handle)
        .expect("content reveals fade");
    for key in [
        "audio-event-fade-in-bottom-1",
        "audio-event-fade-out-bottom-1",
    ] {
        assert!(
            visual.debug_bounds(key).is_some(),
            "hover should reveal {key}"
        );
    }
    assert!(visual.debug_bounds(second_handle).is_none());
    visual.simulate_mouse_move(handle.center(), None, Modifiers::default());
    visual.run_until_parked();
    assert_eq!(visual.debug_bounds(first_handle), Some(handle));

    let cancelled = point(handle.center().x + px(24.0), first.top());
    visual.simulate_mouse_down(handle.center(), MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(cancelled, Some(MouseButton::Left), Modifiers::default());
    visual.run_until_parked();
    assert!(visual.debug_bounds(first_handle).is_some());
    visual.simulate_keystrokes("escape");
    visual.simulate_mouse_up(cancelled, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    assert!(visual.debug_bounds(first_handle).is_none());

    visual.simulate_mouse_move(
        point(second.center().x, second.top() + px(3.0)),
        None,
        Modifiers::default(),
    );
    visual.run_until_parked();
    assert!(visual.debug_bounds(first_handle).is_none());
    assert!(visual.debug_bounds(second_handle).is_none());

    visual.simulate_mouse_move(second.center(), None, Modifiers::default());
    visual.run_until_parked();
    let down = visual.debug_bounds(second_handle).unwrap().center();
    let outside_content = point(down.x + px(32.0), second.top());
    visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(
        outside_content,
        Some(MouseButton::Left),
        Modifiers::default(),
    );
    visual.run_until_parked();
    assert!(visual.debug_bounds(second_handle).is_some());
    visual.simulate_mouse_up(outside_content, MouseButton::Left, Modifiers::default());
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        let project = &view.state.as_ref().unwrap().project;
        let events = project.clip(clip).unwrap().audio_events();
        assert!(events.events[0].fade.is_none());
        assert!(events.events[1].fade.unwrap().shape().fade_in() > 0);
    });
    visual.simulate_mouse_move(first.center(), None, Modifiers::default());
    visual.run_until_parked();
    assert!(visual.debug_bounds(first_handle).is_some());
    assert!(
        visual.debug_bounds(second_handle).is_some(),
        "authored fade remains visible"
    );
}

#[gpui::test]
fn option_f_fades_only_the_selected_event_and_preserves_existing_fades(cx: &mut TestAppContext) {
    let (_files, mut visual, editor, clip) = open(cx);
    edit(
        &mut visual,
        &editor,
        clip,
        AudioEventEdit::Split { at: 48000 },
    );
    focus_events(&mut visual);
    editor.update(&mut visual, |v, _| {
        v.settings.track_defaults.set_test_split_fade(false, 12);
        v.audio_detail.event.selected = Some(2);
        v.audio_detail.event.range = None;
    });
    let before = editor.read_with(&visual, |v, _| v.state.as_ref().unwrap().project.clone());
    visual.simulate_keystrokes("alt-f");
    pump(&editor, &mut visual);
    editor.update(&mut visual, |v, _| {
        let c = v.state.as_ref().unwrap().project.clip(clip).unwrap();
        let events = c.audio_events();
        assert!(events.events[0].fade.is_none());
        let fade = events.events[1].fade.expect("selected event fades");
        assert_eq!(fade.source_start(), 48000);
        assert_eq!(
            fade.shape().curve_laws(),
            [hex_project::ClipFade::DEFAULT_S_CURVE; 2]
        );
        assert_eq!(
            (fade.shape().fade_in(), fade.shape().fade_out()),
            (576, 576)
        );
        assert!(c.fade().is_neutral());
        v.settings.track_defaults.set_test_split_fade(false, 5);
    });
    visual.simulate_keystrokes("alt-f");
    pump(&editor, &mut visual);
    editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Undo)));
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.state.as_ref().unwrap().project, before)
    });
}

#[gpui::test]
fn event_split_uses_committed_auto_fade_in_preview_and_history(cx: &mut TestAppContext) {
    let (_files, mut visual, editor, clip) = open(cx);
    focus_events(&mut visual);
    for enabled in [false, true] {
        editor.update(&mut visual, |v, _| {
            v.settings.track_defaults.set_test_split_fade(enabled, 12);
            v.audio_detail.event.cursor = 48000;
            v.audio_detail.event.range = None;
        });
        visual.simulate_keystrokes("e");
        let preview = editor.read_with(&visual, |v, _| {
            v.audio_detail
                .event
                .pending
                .as_ref()
                .expect("split pending")
                .preview
                .clone()
        });
        assert_eq!(preview.events.len(), 2);
        let fade = enabled.then_some(576);
        assert_eq!(preview.events[0].fade.map(|f| f.shape().fade_out()), fade);
        assert_eq!(preview.events[1].fade.map(|f| f.shape().fade_in()), fade);
        pump(&editor, &mut visual);
        editor.update(&mut visual, |v, _| {
            assert_eq!(
                v.state
                    .as_ref()
                    .unwrap()
                    .project
                    .clip(clip)
                    .unwrap()
                    .audio_events(),
                preview
            );
            let pcm = render_state(v);
            let level = pcm[47000][0];
            assert!(level > 0.);
            assert_eq!(pcm[49000][0], level);
            if enabled {
                for sample in [47999, 48000] {
                    assert!(pcm[sample][0].abs() < level * 0.01);
                }
                // 144 frames into each 576-frame ramp, close to a quarter.
                for sample in [47999 - 144, 48000 + 144] {
                    assert!((pcm[sample][0] / level - 0.15625).abs() < 0.003);
                }
            } else {
                assert_eq!(pcm[48000][0], level);
            }
            assert!(v.enqueue(Request::Undo));
        });
        pump(&editor, &mut visual);
        editor.read_with(&visual, |v, _| {
            assert_eq!(
                v.state
                    .as_ref()
                    .unwrap()
                    .project
                    .clip(clip)
                    .unwrap()
                    .audio_events()
                    .events
                    .len(),
                1
            )
        });
    }
}

#[gpui::test]
fn split_fade_handles_fit_each_event_and_remain_editable_through_history(cx: &mut TestAppContext) {
    use hex_project::{AudioEventFade, ClipFade};

    let (_files, mut visual, editor, clip) = open(cx);
    let length = editor.read_with(&visual, |view, _| {
        view.state
            .as_ref()
            .unwrap()
            .project
            .clip(clip)
            .unwrap()
            .duration()
    });
    edit(
        &mut visual,
        &editor,
        clip,
        AudioEventEdit::SetFade {
            event: 1,
            fade: Some(
                AudioEventFade::new(0, ClipFade::new(length, 0, length / 3, length / 3).unwrap())
                    .unwrap(),
            ),
        },
    );
    edit(
        &mut visual,
        &editor,
        clip,
        AudioEventEdit::Split { at: length / 4 },
    );
    focus_events(&mut visual);
    fade_key(&mut visual, true);
    let assert_handles = |visual: &mut VisualTestContext| {
        for (event, fade_in, fade_out) in [
            (
                "audio-event-1",
                ["audio-event-fade-in-top-1", "audio-event-fade-in-bottom-1"],
                [
                    "audio-event-fade-out-top-1",
                    "audio-event-fade-out-bottom-1",
                ],
            ),
            (
                "audio-event-2",
                ["audio-event-fade-in-top-2", "audio-event-fade-in-bottom-2"],
                [
                    "audio-event-fade-out-top-2",
                    "audio-event-fade-out-bottom-2",
                ],
            ),
        ] {
            let event = visual.debug_bounds(event).unwrap();
            for (side, [top, bottom]) in [("in", fade_in), ("out", fade_out)] {
                let top = visual.debug_bounds(top).expect(top);
                let bottom = visual.debug_bounds(bottom).expect(bottom);
                for handle in [top, bottom] {
                    assert!(handle.left() >= event.left() && handle.right() <= event.right());
                    assert!(handle.top() >= event.top() && handle.bottom() <= event.bottom());
                }
                let distance = if side == "in" {
                    bottom.left() - event.left()
                } else {
                    event.right() - bottom.right()
                };
                assert!(distance <= px(2.0));
            }
        }
    };
    assert_handles(&mut visual);
    let before = editor.read_with(&visual, |view, _| {
        view.state.as_ref().unwrap().project.snapshot()
    });
    let handle = visual
        .debug_bounds("audio-event-fade-in-top-1")
        .unwrap()
        .center();
    let target = point(handle.x - px(24.0), handle.y);
    visual.simulate_mouse_down(handle, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(target, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    assert_handles(&mut visual);
    visual.simulate_mouse_up(target, MouseButton::Left, Modifiers::default());
    assert_handles(&mut visual);
    pump(&editor, &mut visual);
    assert_handles(&mut visual);
    let after = editor.read_with(&visual, |view, _| {
        let project = &view.state.as_ref().unwrap().project;
        let fades = project.clip(clip).unwrap().audio_events();
        let left_fade = fades.events[0].fade.unwrap();
        let right_fade = fades.events[1].fade.unwrap();
        assert_eq!(left_fade.source_start(), 0);
        assert_eq!(left_fade.shape().span(), length / 4);
        assert!(left_fade.shape().fade_in() < length / 4);
        // The cut fade in uses both ramps on the left. Dragging its upper
        // handle makes room for the other ramp, as between any two fades.
        assert_eq!(
            left_fade.shape().fade_in() + left_fade.shape().fade_out(),
            length / 4
        );
        assert_eq!(right_fade.source_start(), length / 4);
        assert_eq!(right_fade.shape().span(), length - length / 4);
        assert_eq!(right_fade.shape().fade_in(), length / 3 - length / 4);
        assert!((749..=751).contains(&right_fade.shape().in_floor()));
        assert_eq!(right_fade.shape().fade_out(), length / 3);
        project.snapshot()
    });
    for (request, snapshot) in [(Request::Undo, before), (Request::Redo, after)] {
        editor.update(&mut visual, |view, _| assert!(view.enqueue(request)));
        pump(&editor, &mut visual);
        assert_handles(&mut visual);
        editor.read_with(&visual, |view, _| {
            assert_eq!(view.state.as_ref().unwrap().project.snapshot(), snapshot)
        });
    }
    // Splitting halfway through event 2's fade-out leaves both parts on the
    // original curve: the left ends and the right starts at half level.
    let split_out = length - length / 6;
    edit(
        &mut visual,
        &editor,
        clip,
        AudioEventEdit::Split { at: split_out },
    );
    editor.read_with(&visual, |view, _| {
        let project = &view.state.as_ref().unwrap().project;
        let row = project.clip(clip).unwrap();
        let root = row.audio_event_root();
        let events = row.audio_events();
        assert_eq!(events.events.len(), 3);
        let middle_fade = events.events[1].fade.unwrap().shape();
        assert_eq!(middle_fade.fade_out(), split_out - (length - length / 3));
        assert!((499..=501).contains(&middle_fade.out_floor()));
        let tail = events.events[2];
        let tail_fade = tail.fade.unwrap();
        assert_eq!(tail_fade.source_start(), split_out);
        assert_eq!(tail_fade.shape().span(), length - split_out);
        assert_eq!(tail_fade.shape().fade_out(), length - split_out);
        let samples = super::fades::event_fade_samples(
            &root,
            tail,
            tail_fade,
            tail.start..tail.end,
            project.tempo_map(),
        );
        let (at, level) = samples.first().copied().unwrap();
        assert_eq!(at, 0.0);
        assert!((level - 0.5).abs() < 0.002, "{level}");
        assert_eq!(samples.last().copied(), Some((1.0, 0.0)));
    });
    assert!(
        visual.debug_bounds("audio-event-fade-shade-2").is_some(),
        "left half of a split fade-out must paint its cropped fade curve"
    );
    assert!(
        visual.debug_bounds("audio-event-fade-shade-3").is_some(),
        "right half of a split fade-out must paint its cropped fade curve"
    );
    editor.update(&mut visual, |view, _| assert!(view.enqueue(Request::Undo)));
    pump(&editor, &mut visual);
    assert_handles(&mut visual);
    for (event, start, end) in [
        (1, length / 16, length / 4),
        (2, length / 4, length / 4 + length / 64),
    ] {
        edit(
            &mut visual,
            &editor,
            clip,
            AudioEventEdit::Trim { event, start, end },
        );
        assert_handles(&mut visual);
    }
    editor.read_with(&visual, |view, _| {
        assert!(view.error.is_none(), "{:?}", view.error);
        let project = &view.state.as_ref().unwrap().project;
        let events = project.clip(clip).unwrap().audio_events();
        assert_eq!(events.events[0].start, length / 16);
        assert_eq!(events.events[1].length(), length / 64);
    });
}

#[gpui::test]
fn event_fade_drag_keeps_pending_paint_then_one_undo_and_reset(cx: &mut TestAppContext) {
    event_fade_drag_across_waveform_views(cx, EventFadeFixture::Original);
}

#[gpui::test]
fn pitched_frame_event_fade_keeps_both_waveforms_through_commit_and_history(
    cx: &mut TestAppContext,
) {
    event_fade_drag_across_waveform_views(cx, EventFadeFixture::Pitched);
}

#[gpui::test]
fn reversed_pitched_event_fade_keeps_both_waveforms_through_commit_and_history(
    cx: &mut TestAppContext,
) {
    event_fade_drag_across_waveform_views(cx, EventFadeFixture::ReversedPitched);
}

#[gpui::test]
fn directed_legacy_pitched_event_fade_keeps_both_waveforms_through_commit_and_history(
    cx: &mut TestAppContext,
) {
    event_fade_drag_across_waveform_views(cx, EventFadeFixture::ReversedPitchedLegacy);
}

enum EventFadeFixture {
    Original,
    Pitched,
    ReversedPitched,
    ReversedPitchedLegacy,
}

fn event_fade_drag_across_waveform_views(cx: &mut TestAppContext, fixture: EventFadeFixture) {
    use crate::editor::waveform_geometry::painted_clip_waveform_outline;

    let (files, mut visual, editor, clip) = open(cx);
    let pitched = !matches!(fixture, EventFadeFixture::Original);
    let reversed = matches!(
        fixture,
        EventFadeFixture::ReversedPitched | EventFadeFixture::ReversedPitchedLegacy
    );
    let legacy = matches!(fixture, EventFadeFixture::ReversedPitchedLegacy);
    if legacy {
        editor.update(&mut visual, |view, _| {
            assert!(view.enqueue(Request::Edit(Command::from(
                hex_project::ClipCommand::SetClipFades {
                    clip,
                    fade_in: 97,
                    fade_out: 0,
                }
            ))));
        });
        pump(&editor, &mut visual);
    }
    if pitched {
        editor.update(&mut visual, |view, _| {
            assert!(view.enqueue(Request::Edit(Command::from(
                hex_project::ClipCommand::SetAudioClipPitch { clip, cents: 137 }
            ))));
        });
        pump(&editor, &mut visual);
    }
    if reversed {
        editor.update(&mut visual, |view, _| {
            assert!(view.enqueue(Request::Edit(Command::from(
                hex_project::ClipCommand::ReverseClips(vec![clip])
            ))));
        });
        pump(&editor, &mut visual);
        editor.read_with(&visual, |view, _| {
            assert!(view.error.is_none(), "{:?}", view.error);
            let edit = view
                .state
                .as_ref()
                .unwrap()
                .project
                .clip(clip)
                .unwrap()
                .audio_edit()
                .unwrap();
            assert!(edit.content_view.unwrap().window.reversed);
            if legacy {
                assert_eq!(
                    edit.domain.fade_clock,
                    hex_project::AudioClipFadeClock::LegacyRoot
                );
                assert_eq!(edit.domain.fade.fade_in(), 97);
            }
        });
    }
    let before_event_fade_pcm =
        editor.read_with(&visual, |view, _| render_accepted_event(view, clip));
    let source = pitched.then(|| {
        editor.read_with(&visual, |view, _| {
            let source = view.state.as_ref().unwrap().audio_clip_waveforms[&clip]
                .event_source
                .as_ref()
                .and_then(|source| source.frame_waveform())
                .unwrap();
            assert!(source.bounded_samples(0..1, 1).is_none());
            Arc::clone(source)
        })
    });
    editor.update(&mut visual, |v, cx| {
        v.viewport = Some(Viewport::fit(96_000));
        cx.notify();
    });
    visual.run_until_parked();
    let thumbnail =
        |visual: &mut VisualTestContext| painted_clip_waveform_outline(&editor, visual, clip);
    let event_outline = |visual: &mut VisualTestContext| {
        let bounds = visual.debug_bounds("audio-event-waveform-1").unwrap();
        editor.read_with(visual, |view, _| {
            view.audio_detail
                .waveform_geometry_cache
                .borrow()
                .painted_waveforms()
                .iter()
                .rev()
                .find(|paint| paint.bounds == bounds)
                .expect("completed event waveform paint")
                .outline_fingerprint
        })
    };
    let original_thumbnail = thumbnail(&mut visual);
    let original_event = event_outline(&mut visual);
    focus_events(&mut visual);
    fade_key(&mut visual, true);
    let before = editor.read_with(&visual, |v, _| v.state.as_ref().unwrap().project.snapshot());
    let down = visual
        .debug_bounds("audio-event-fade-in-top-1")
        .unwrap()
        .center();
    visual.simulate_mouse_move(down, None, Modifiers::default());
    visual.run_until_parked();
    assert_eq!(
        visual.rendered_cursor_style(),
        Some(gpui::CursorStyle::Arrow)
    );
    crate::editor::fade_handles::paint_probe::assert_style(
        &mut visual,
        "audio-event-fade-in-top-1",
        crate::theme::FadeHandleState::Hover,
    );
    let target = point(down.x + px(64.0), down.y);
    visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(target, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    let held = visual.debug_bounds("audio-event-fade-in-top-1").unwrap();
    let held_thumbnail = thumbnail(&mut visual);
    assert_ne!(
        held_thumbnail, original_thumbnail,
        "event fade reshapes the Arrangement thumbnail"
    );
    let held_event = event_outline(&mut visual);
    assert_ne!(
        held_event, original_event,
        "held fade reshapes the event waveform"
    );
    use crate::{editor::fade_handles::paint_probe, theme::FadeHandleState};
    paint_probe::assert_style(
        &mut visual,
        "audio-event-fade-in-top-1",
        FadeHandleState::Active,
    );
    paint_probe::assert_style(
        &mut visual,
        "audio-event-fade-out-top-1",
        FadeHandleState::Idle,
    );
    assert!(held.center().x > down.x + px(20.0));
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before);
        assert!(matches!(
            v.audio_detail.event.gesture.as_ref().unwrap().operation,
            Some(AudioEventEdit::SetFade {
                event: 1,
                fade: Some(_)
            })
        ));
    });
    visual.simulate_mouse_up(target, MouseButton::Left, Modifiers::default());
    fade_key(&mut visual, false);
    repaint(&mut visual, &editor);
    assert_eq!(visual.debug_bounds("audio-event-fade-in-top-1"), Some(held));
    editor.read_with(&visual, |v, _| {
        assert!(v.audio_detail.event.gesture.is_none());
        assert!(v.audio_detail.event.pending.is_some());
        assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before);
    });
    for _ in 0..3 {
        editor.update(&mut visual, |v, _| {
            v.timeline_caches
                .waveform_geometry_cache
                .borrow_mut()
                .clear_paint_samples();
        });
        repaint(&mut visual, &editor);
        assert_eq!(thumbnail(&mut visual), held_thumbnail);
        assert_eq!(event_outline(&mut visual), held_event);
        paint_probe::assert_style(
            &mut visual,
            "audio-event-fade-in-top-1",
            FadeHandleState::Active,
        );
    }
    visual.simulate_keystrokes("escape");
    repaint(&mut visual, &editor);
    assert_eq!(
        visual.debug_bounds("audio-event-fade-in-top-1"),
        Some(held),
        "admitted fade survives input cancellation"
    );
    pump(&editor, &mut visual);
    repaint(&mut visual, &editor);
    paint_probe::assert_not_active(&mut visual, "audio-event-fade-in-top-1");
    assert_eq!(thumbnail(&mut visual), held_thumbnail);
    assert_eq!(event_outline(&mut visual), held_event);
    let accepted = editor.read_with(&visual, |v, _| {
        assert!(v.error.is_none(), "{:?}", v.error);
        assert!(v.audio_detail.event.pending.is_none());
        if let Some(source) = &source {
            assert!(Arc::ptr_eq(
                source,
                v.state.as_ref().unwrap().audio_clip_waveforms[&clip]
                    .event_source
                    .as_ref()
                    .and_then(|source| source.frame_waveform())
                    .unwrap()
            ));
        }
        let event = v
            .state
            .as_ref()
            .unwrap()
            .project
            .clip(clip)
            .unwrap()
            .audio_events()
            .events[0];
        let fade = event.fade.unwrap().shape();
        assert!(fade.fade_in() > 0);
        assert_eq!(fade.curve_laws()[0], hex_project::ClipFade::DEFAULT_S_CURVE);
        v.state.as_ref().unwrap().project.snapshot()
    });
    editor.read_with(&visual, |v, _| {
        let pcm = render_accepted_event(v, clip);
        let count = v
            .state
            .as_ref()
            .unwrap()
            .project
            .clip(clip)
            .unwrap()
            .audio_events()
            .events[0]
            .fade
            .unwrap()
            .shape()
            .fade_in() as usize;
        let position = |source| {
            if reversed {
                pcm.len() - 1 - source
            } else {
                source
            }
        };
        assert_eq!(pcm[position(0)], [0.0; 2]);
        if legacy {
            assert_eq!(pcm[0], [0.0; 2]);
        }
        let t = 1.0 / (count - 1) as f32;
        assert!(
            (pcm[position(1)][0] - before_event_fade_pcm[position(1)][0] * t * t * (3.0 - 2.0 * t))
                .abs()
                < 1e-7
        );
        assert_eq!(
            pcm[position(count - 1)],
            before_event_fade_pcm[position(count - 1)]
        );
    });
    assert_eq!(visual.debug_bounds("audio-event-fade-in-top-1"), Some(held));
    visual.simulate_keystrokes("cmd-z");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before)
    });
    assert_eq!(thumbnail(&mut visual), original_thumbnail);
    assert_eq!(event_outline(&mut visual), original_event);
    visual.simulate_keystrokes("cmd-shift-z");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.state.as_ref().unwrap().project.snapshot(), accepted)
    });
    assert_eq!(thumbnail(&mut visual), held_thumbnail);
    assert_eq!(event_outline(&mut visual), held_event);
    let diamond = visual
        .debug_bounds("audio-event-fade-in-curve-1")
        .unwrap()
        .center();
    visual.simulate_event(gpui::MouseDownEvent {
        position: diamond,
        button: MouseButton::Left,
        modifiers: Modifiers::default(),
        click_count: 2,
        first_mouse: false,
    });
    visual.simulate_mouse_up(diamond, MouseButton::Left, Modifiers::default());
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        let fade = v
            .state
            .as_ref()
            .unwrap()
            .project
            .clip(clip)
            .unwrap()
            .audio_events()
            .events[0]
            .fade
            .unwrap();
        assert!(fade.shape().fade_in() > 0);
        assert!(!fade.shape().ramp_is_curved(false));
    });
    visual.simulate_keystrokes("cmd-z");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.state.as_ref().unwrap().project.snapshot(), accepted)
    });
    let at = visual
        .debug_bounds("audio-event-fade-in-top-1")
        .unwrap()
        .center();
    visual.simulate_event(gpui::MouseDownEvent {
        position: at,
        button: MouseButton::Left,
        modifiers: Modifiers::default(),
        click_count: 2,
        first_mouse: false,
    });
    visual.simulate_mouse_up(at, MouseButton::Left, Modifiers::default());
    pump(&editor, &mut visual);
    repaint(&mut visual, &editor);
    assert!(visual.debug_bounds("audio-event-fade-in-top-1").is_none());
    editor.read_with(&visual, |v, _| {
        assert!(
            v.state
                .as_ref()
                .unwrap()
                .project
                .clip(clip)
                .unwrap()
                .audio_events()
                .events[0]
                .fade
                .is_none()
        )
    });
    visual.simulate_keystrokes("cmd-z");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.state.as_ref().unwrap().project.snapshot(), accepted)
    });
    let original_path = editor.read_with(&visual, |v, _| {
        v.state
            .as_ref()
            .unwrap()
            .project
            .assets()
            .next()
            .unwrap()
            .path()
            .to_owned()
    });
    let original_bytes = std::fs::read(&original_path).unwrap();
    let saved = files.root().join("event-fades.hex");
    editor.update(&mut visual, |v, _| {
        assert!(v.enqueue(Request::SaveNew(saved.clone())))
    });
    pump(&editor, &mut visual);
    let previous_generation = editor.read_with(&visual, |v, _| v.project_generation);
    editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Open(saved))));
    pump(&editor, &mut visual);
    editor.update(&mut visual, |v, cx| {
        assert!(v.error.is_none(), "{:?}", v.error);
        assert_ne!(
            v.project_generation, previous_generation,
            "open installs the saved document"
        );
        assert_eq!(v.state.as_ref().unwrap().project.snapshot(), accepted);
        let pcm = render_accepted_event(v, clip);
        assert_eq!(pcm[if reversed { pcm.len() - 1 } else { 0 }], [0.0; 2]);
        v.selected_track = Some(v.state.as_ref().unwrap().project.tracks()[0].id());
        v.selected_clip = Some(clip);
        v.audio_detail.clip_view_open = true;
        v.device_panel.active = false;
        cx.notify();
    });
    repaint(&mut visual, &editor);
    assert!(
        visual.debug_bounds("audio-event-fade-in-top-1").is_some(),
        "reopened non-default fades stay visible with F released"
    );
    assert_eq!(std::fs::read(&original_path).unwrap(), original_bytes);
}
#[gpui::test]
fn event_fade_escape_blur_stale_and_nonfinite_capture_never_commit(cx: &mut TestAppContext) {
    for cancel in 0..4 {
        let (_files, mut visual, editor, clip) = open(cx);
        let original = repaint_fade_outlines(&mut visual, &editor, clip);
        focus_events(&mut visual);
        fade_key(&mut visual, true);
        let before = editor.read_with(&visual, |v, _| v.state.as_ref().unwrap().project.snapshot());
        let down = visual
            .debug_bounds("audio-event-fade-out-top-1")
            .unwrap()
            .center();
        let target = point(down.x - px(64.0), down.y);
        visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(target, MouseButton::Left, Modifiers::default());
        let held = repaint_fade_outlines(&mut visual, &editor, clip);
        assert_ne!(held.0, original.0);
        assert_ne!(held.1, original.1);
        editor.read_with(&visual, |v, _| {
            assert!(
                v.audio_detail
                    .event
                    .gesture
                    .as_ref()
                    .unwrap()
                    .operation
                    .is_some()
            )
        });
        match cancel {
            0 => visual.simulate_keystrokes("escape"),
            1 => visual.update(|window, cx| editor.read(cx).browser.search.read(cx).focus(window)),
            2 => editor.update(&mut visual, |v, cx| {
                v.project_generation += 1;
                cx.notify();
            }),
            _ => visual.update(|window, cx| {
                editor.update(cx, |v, cx| {
                    assert!(v.update_audio_event_fade_pointer(
                        point(px(f32::NAN), target.y),
                        false,
                        false,
                        false,
                        window,
                        cx
                    ));
                })
            }),
        }
        visual.simulate_mouse_up(target, MouseButton::Left, Modifiers::default());
        fade_key(&mut visual, false);
        assert_eq!(repaint_fade_outlines(&mut visual, &editor, clip), original);
        editor.read_with(&visual, |v, _| {
            assert_eq!(
                v.state.as_ref().unwrap().project.snapshot(),
                before,
                "cancel {cancel}"
            );
            assert!(
                v.audio_detail.event.gesture.is_none() && v.audio_detail.event.pending.is_none(),
                "cancel {cancel}: held={} pending={} last={:?}",
                v.audio_detail.event.gesture.is_some(),
                v.audio_detail.event.pending.is_some(),
                v.test_probes.last_enqueued_edit
            );
            assert!(v.test_probes.last_enqueued_edit.is_none());
        });
        let (held_f, fade_hover, handle_hover) = editor.read_with(&visual, |v, _| {
            (
                v.audio_detail.event.fade_key_held,
                v.audio_detail.event.fade_hover,
                v.audio_detail.event.fade_handle_hover,
            )
        });
        assert!(
            visual.debug_bounds("audio-event-fade-out-top-1").is_none(),
            "cancel {cancel}: held_f={held_f} fade_hover={fade_hover:?} handle_hover={handle_hover:?}"
        );
    }
}

#[gpui::test]
fn event_fade_warped_moved_source_uses_local_clock_after_zoom_and_pan(cx: &mut TestAppContext) {
    warped_event_fade_workflow(cx, WarpedFadeFixture::Single);
}

#[gpui::test]
fn event_fade_warped_shared_repeat_keeps_both_waveforms_through_ack(cx: &mut TestAppContext) {
    warped_event_fade_workflow(cx, WarpedFadeFixture::SharedRepeat);
}

#[gpui::test]
fn event_fade_warped_tempo_repeat_keeps_both_waveforms_through_ack(cx: &mut TestAppContext) {
    warped_event_fade_workflow(cx, WarpedFadeFixture::TempoRepeat);
}

#[gpui::test]
fn event_fade_warped_reversed_keeps_both_waveforms_through_ack(cx: &mut TestAppContext) {
    warped_event_fade_workflow(cx, WarpedFadeFixture::Reversed);
}

#[gpui::test]
fn event_fade_warped_reversed_tempo_repeat_crop_keeps_both_waveforms_through_ack(
    cx: &mut TestAppContext,
) {
    warped_event_fade_workflow(cx, WarpedFadeFixture::ReversedTempoRepeat);
}

enum WarpedFadeFixture {
    Single,
    SharedRepeat,
    TempoRepeat,
    Reversed,
    ReversedTempoRepeat,
}

// These tests compare exact outlines across separately prepared revisions.
// Keep their simultaneous source summaries within the shared peak budget so
// another test cannot change the bin resolution between preview and receipt.
fn open_fade_fixture(
    cx: &mut TestAppContext,
) -> (
    Arc<crate::editor::test_environment::Environment>,
    VisualTestContext,
    Entity<EditorView>,
    ClipId,
) {
    let fixture = crate::editor::clip_drag_ui_test::upper_rail_fixture_with_frames(
        cx,
        hex_session::service::Service::new(48_000, 32, 8_000_000).unwrap(),
        12_000,
    );
    open_fixture(cx, fixture)
}

fn warped_event_fade_workflow(cx: &mut TestAppContext, fixture: WarpedFadeFixture) {
    use crate::editor::waveform_geometry::painted_clip_waveform_outline;
    let (_files, mut visual, editor, clip) = open_fade_fixture(cx);
    editor.update(&mut visual, |v, _| {
        let settings = hex_project::default_audio_warp(
            v.state.as_ref().unwrap().project.clip(clip).unwrap(),
            v.state.as_ref().unwrap().project.tempo_map(),
            hex_project::WarpMode::RePitch,
        )
        .unwrap();
        assert!(v.enqueue(Request::Edit(Command::from(
            hex_project::ClipCommand::SetAudioClipWarp {
                clip,
                settings: Some(settings)
            }
        ))));
    });
    pump(&editor, &mut visual);
    let length = editor.read_with(&visual, |v, _| {
        v.state
            .as_ref()
            .unwrap()
            .project
            .clip(clip)
            .unwrap()
            .audio_event_root()
            .domain
            .clock
            .length()
    });
    assert!(length > 12_000, "fixture must use Q32.32 beats");
    if !matches!(fixture, WarpedFadeFixture::SharedRepeat) {
        editor.update(&mut visual, |v, _| {
            assert!(v.enqueue(Request::Edit(Command::from(
                hex_project::TrackCommand::SetTempoPoint {
                    beat: hex_project::BeatTime::from_raw(length / 2),
                    tempo: hex_project::Tempo::new(240_000_000).unwrap(),
                },
            ))));
        });
        pump(&editor, &mut visual);
    }
    edit(
        &mut visual,
        &editor,
        clip,
        AudioEventEdit::Split { at: length / 2 },
    );
    edit(
        &mut visual,
        &editor,
        clip,
        AudioEventEdit::Move {
            event: 1,
            start: length / 2,
        },
    );
    if matches!(fixture, WarpedFadeFixture::SharedRepeat) {
        let track = editor.read_with(&visual, |v, _| {
            v.state.as_ref().unwrap().project.tracks()[0].id()
        });
        for command in [
            Command::from(hex_project::ClipCommand::MoveClip {
                clip,
                track,
                start: 6_000,
            }),
            Command::from(hex_project::ClipCommand::ResizeAudioClipView {
                clip,
                operation: hex_project::AudioViewResizeOperation::RepeatOuterEnd {
                    project_frame: 42_000,
                },
            }),
            Command::from(hex_project::ClipCommand::ResizeAudioClipView {
                clip,
                operation: hex_project::AudioViewResizeOperation::PlayStart {
                    position: length / 4,
                },
            }),
        ] {
            editor.update(&mut visual, |v, _| {
                assert!(v.enqueue(Request::Edit(command)))
            });
            pump(&editor, &mut visual);
        }
        editor.read_with(&visual, |v, _| {
            assert!(v.error.is_none(), "{:?}", v.error);
            let pending = v.audio_pub.pending_playback.as_ref().unwrap();
            let prepared = pending
                .prepared_revision
                .as_ref()
                .or_else(|| pending.playback.prepared_revision())
                .unwrap();
            let view = prepared
                .arrangement()
                .audio_clip_views()
                .iter()
                .find(|view| view.clip == clip)
                .unwrap();
            assert_eq!(view.repeat.unwrap().phase, 3_000);
        });
    } else if matches!(
        fixture,
        WarpedFadeFixture::TempoRepeat | WarpedFadeFixture::ReversedTempoRepeat
    ) {
        editor.update(&mut visual, |v, _| {
            assert!(v.enqueue(Request::Edit(Command::from(
                hex_project::ClipCommand::ResizeAudioClipView {
                    clip,
                    operation: hex_project::AudioViewResizeOperation::RepeatOuterEnd {
                        project_frame: 27_000
                    },
                }
            ))));
        });
        pump(&editor, &mut visual);
        editor.read_with(&visual, |v, _| {
            assert!(v.error.is_none(), "{:?}", v.error);
            let state = v.state.as_ref().unwrap();
            let source = state.audio_clip_waveforms[&clip]
                .event_source
                .as_ref()
                .unwrap();
            assert!(source.repeat.is_none());
            let reads = source.occurrences.as_ref().unwrap().reads();
            assert!(reads.len() >= 3);
            assert_ne!(
                reads[0].placement.root_frame_length,
                reads[1].placement.root_frame_length
            );
        });
    }
    let reversed = matches!(
        fixture,
        WarpedFadeFixture::Reversed | WarpedFadeFixture::ReversedTempoRepeat
    );
    if reversed {
        let duration = editor.read_with(&visual, |v, _| {
            v.state
                .as_ref()
                .unwrap()
                .project
                .clip(clip)
                .unwrap()
                .duration()
        });
        for command in [
            Command::from(hex_project::ClipCommand::SetClipFadeEnvelope {
                clip,
                fade: hex_project::ClipFade::new(duration, 0, 500, 1_500).unwrap(),
            }),
            Command::from(hex_project::ClipCommand::ReverseClips(vec![clip])),
        ] {
            editor.update(&mut visual, |v, _| {
                assert!(v.enqueue(Request::Edit(command)))
            });
            pump(&editor, &mut visual);
        }
        if matches!(fixture, WarpedFadeFixture::ReversedTempoRepeat) {
            editor.update(&mut visual, |v, _| {
                assert!(v.enqueue(Request::Edit(Command::from(
                    hex_project::ClipCommand::TrimClipEdge {
                        clip,
                        edge: hex_project::TrimEdge::Left,
                        frame: 500,
                    },
                ))));
            });
            pump(&editor, &mut visual);
        }
        editor.read_with(&visual, |v, _| {
            assert!(v.error.is_none(), "{:?}", v.error);
            let state = v.state.as_ref().unwrap();
            let reads = state.audio_clip_waveforms[&clip]
                .event_source
                .as_ref()
                .unwrap()
                .occurrences
                .as_ref()
                .unwrap()
                .directed()
                .unwrap();
            let first = reads.spans().first().unwrap().destination().start;
            let last = reads.spans().last().unwrap().destination().end - 1;
            assert!(reads.position_q32(first).unwrap() > reads.position_q32(last).unwrap());
        });
    }
    editor.update(&mut visual, |v, cx| {
        v.viewport = Some(Viewport::fit(
            if matches!(
                fixture,
                WarpedFadeFixture::Single | WarpedFadeFixture::Reversed
            ) {
                12_000
            } else {
                48_000
            },
        ));
        v.audio_detail.event.viewport = Some(crate::editor::viewport::Viewport {
            start: 3_000,
            length: 9_000,
        });
        cx.notify();
    });
    visual.run_until_parked();
    let thumbnail =
        |visual: &mut VisualTestContext| painted_clip_waveform_outline(&editor, visual, clip);
    let event_outline = |visual: &mut VisualTestContext| {
        let bounds = visual.debug_bounds("audio-event-waveform-1").unwrap();
        editor.read_with(visual, |view, _| {
            view.audio_detail
                .waveform_geometry_cache
                .borrow()
                .painted_waveforms()
                .iter()
                .rev()
                .find(|paint| paint.bounds == bounds)
                .expect("completed warped event waveform")
                .outline_fingerprint
        })
    };
    let original = (thumbnail(&mut visual), event_outline(&mut visual));
    focus_events(&mut visual);
    fade_key(&mut visual, true);
    let before = editor.read_with(&visual, |v, _| {
        v.state
            .as_ref()
            .unwrap()
            .project
            .clip(clip)
            .unwrap()
            .clone()
    });
    let down = visual
        .debug_bounds("audio-event-fade-in-top-1")
        .unwrap()
        .center();
    let target = point(down.x + px(48.0), down.y);
    visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(target, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    let held = visual.debug_bounds("audio-event-fade-in-top-1").unwrap();
    let preview = (thumbnail(&mut visual), event_outline(&mut visual));
    assert_ne!(
        preview.0, original.0,
        "warped Arrangement waveform responds live"
    );
    assert_ne!(preview.1, original.1, "warped event waveform responds live");
    visual.simulate_mouse_up(target, MouseButton::Left, Modifiers::default());
    fade_key(&mut visual, false);
    repaint(&mut visual, &editor);
    editor.read_with(&visual, |v, _| {
        assert!(v.audio_detail.event.pending.is_some())
    });
    assert_eq!(
        (thumbnail(&mut visual), event_outline(&mut visual)),
        preview
    );
    assert_eq!(visual.debug_bounds("audio-event-fade-in-top-1"), Some(held));
    pump(&editor, &mut visual);
    repaint(&mut visual, &editor);
    editor.read_with(&visual, |v, _| {
        assert!(v.error.is_none(), "{:?}", v.error);
        let current = v.state.as_ref().unwrap().project.clip(clip).unwrap();
        assert_eq!(
            (current.start(), current.duration()),
            (before.start(), before.duration())
        );
        assert_eq!(
            current.audio_event_root().domain.warp,
            before.audio_event_root().domain.warp
        );
        let event = current.audio_events().events[0];
        assert_eq!((event.start, event.source_start), (length / 2, 0));
        let fade = event.fade.unwrap();
        assert_eq!(fade.source_start(), 0);
        assert_eq!(fade.shape().span(), length / 2);
        assert!(fade.shape().fade_in() > 0);
    });
    assert_eq!(visual.debug_bounds("audio-event-fade-in-top-1"), Some(held));
    assert_eq!(
        (thumbnail(&mut visual), event_outline(&mut visual)),
        preview
    );
    visual.simulate_keystrokes("cmd-z");
    pump(&editor, &mut visual);
    assert_eq!(
        (thumbnail(&mut visual), event_outline(&mut visual)),
        original
    );
    visual.simulate_keystrokes("cmd-shift-z");
    pump(&editor, &mut visual);
    assert_eq!(
        (thumbnail(&mut visual), event_outline(&mut visual)),
        preview
    );
    if reversed {
        fade_key(&mut visual, true);
        let down = visual
            .debug_bounds("audio-event-fade-in-top-1")
            .unwrap()
            .center();
        let target = point(down.x - px(24.0), down.y);
        visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(target, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        assert_ne!(thumbnail(&mut visual), preview.0);
        assert_ne!(event_outline(&mut visual), preview.1);
        visual.simulate_keystrokes("escape");
        visual.simulate_mouse_up(target, MouseButton::Left, Modifiers::default());
        fade_key(&mut visual, false);
        repaint(&mut visual, &editor);
        assert_eq!(
            (thumbnail(&mut visual), event_outline(&mut visual)),
            preview
        );
        editor.read_with(&visual, |v, _| {
            assert!(v.audio_detail.event.pending.is_none());
        });
    }
}
#[gpui::test]
fn event_fade_f_respects_computer_keyboard_and_search_focus(cx: &mut TestAppContext) {
    let (_files, mut visual, editor, _) = open(cx);
    focus_events(&mut visual);
    let before = editor.read_with(&visual, |v, _| v.state.as_ref().unwrap().project.snapshot());
    editor.update(&mut visual, |v, _| {
        v.recording.computer_keyboard.enabled = true
    });
    fade_key(&mut visual, true);
    assert!(visual.debug_bounds("audio-event-fade-in-top-1").is_none());
    fade_key(&mut visual, false);
    editor.update(&mut visual, |v, _| {
        v.recording.computer_keyboard.enabled = false
    });
    visual.simulate_keystrokes("cmd-f");
    fade_key(&mut visual, true);
    assert!(visual.debug_bounds("audio-event-fade-in-top-1").is_none());
    fade_key(&mut visual, false);
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before)
    });
}

#[gpui::test]
fn event_fade_single_sample_can_author_both_ends_after_zoom(cx: &mut TestAppContext) {
    let (_files, mut visual, editor, clip) = open(cx);
    edit(&mut visual, &editor, clip, AudioEventEdit::Split { at: 1 });
    editor.update(&mut visual, |v, cx| {
        v.audio_detail.event.viewport = Some(crate::editor::viewport::Viewport {
            start: 0,
            length: 16,
        });
        cx.notify();
    });
    visual.run_until_parked();
    focus_events(&mut visual);
    fade_key(&mut visual, true);
    let leading = visual
        .debug_bounds("audio-event-fade-in-top-1")
        .unwrap()
        .center();
    let trailing = visual
        .debug_bounds("audio-event-fade-out-top-1")
        .unwrap()
        .center();
    let target = point(trailing.x - px(64.0), trailing.y);
    visual.simulate_mouse_down(trailing, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(target, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(target, MouseButton::Left, Modifiers::default());
    editor.read_with(&visual, |v, _| {
        assert!(
            matches!(
                (v.test_probes.last_enqueued_edit)
                    .as_ref()
                    .and_then(|c| c.as_clip())
                    .cloned(),
                Some(hex_project::ClipCommand::EditAudioEvents {
                    operation: AudioEventEdit::SetFade {
                        event: 1,
                        fade: Some(_)
                    },
                    ..
                })
            ),
            "single-sample fade-out must dispatch a real edit"
        )
    });
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        assert!(v.error.is_none(), "{:?}", v.error);
        let e = v
            .state
            .as_ref()
            .unwrap()
            .project
            .clip(clip)
            .unwrap()
            .audio_events()
            .events[0];
        assert_eq!(e.fade.unwrap().shape().fade_out(), 1);
    });
    assert_eq!(leading.y, trailing.y);
    assert_eq!(trailing.x - leading.x, px(8.0));
    let down = visual
        .debug_bounds("audio-event-fade-in-top-1")
        .unwrap()
        .center();
    let target = point(down.x + px(64.0), down.y);
    visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(target, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(target, MouseButton::Left, Modifiers::default());
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        let fade = v
            .state
            .as_ref()
            .unwrap()
            .project
            .clip(clip)
            .unwrap()
            .audio_events()
            .events[0]
            .fade
            .unwrap();
        // Top handles push each other: the fade in takes the single sample.
        assert_eq!((fade.shape().fade_in(), fade.shape().fade_out()), (1, 0));
    });
    fade_key(&mut visual, false);
    assert!(visual.debug_bounds("audio-event-fade-in-top-1").is_some());
    assert!(visual.debug_bounds("audio-event-fade-out-top-1").is_some());
}

fn render_accepted_event(v: &EditorView, clip: ClipId) -> Vec<hex_engine::Frame> {
    let state = v.state.as_ref().unwrap();
    let pending = v
        .audio_pub
        .pending_playback
        .as_ref()
        .expect("actual worker accepted playback");
    assert_eq!(
        (pending.project_generation, pending.project_revision),
        (v.project_generation, state.revision)
    );
    let prepared = pending
        .prepared_revision
        .as_ref()
        .or_else(|| pending.playback.prepared_revision())
        .unwrap();
    let clip = state.project.clip(clip).unwrap();
    let mut renderer = hex_engine::Renderer::new(prepared.arrangement());
    renderer.seek(clip.start());
    renderer.play();
    let mut pcm = vec![[0.0; 2]; clip.duration() as usize];
    for block in pcm.chunks_mut(257) {
        renderer.render(block).unwrap();
    }
    pcm
}
#[gpui::test]
fn event_fade_curves_and_lower_knots_keep_source_and_resolve_final_snap_modifier(
    cx: &mut TestAppContext,
) {
    let (_files, mut visual, editor, clip) = open(cx);
    focus_events(&mut visual);
    fade_key(&mut visual, true);
    for (selector, delta) in [
        ("audio-event-fade-in-top-1", 64.0),
        ("audio-event-fade-out-top-1", -64.0),
    ] {
        let down = visual.debug_bounds(selector).unwrap().center();
        let target = point(down.x + px(delta), down.y);
        visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(target, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_up(target, MouseButton::Left, Modifiers::default());
        pump(&editor, &mut visual);
    }
    let before_curve =
        editor.read_with(&visual, |v, _| v.state.as_ref().unwrap().project.snapshot());
    let original = editor.read_with(&visual, |v, _| {
        v.state
            .as_ref()
            .unwrap()
            .project
            .clip(clip)
            .unwrap()
            .audio_events()
            .events[0]
    });
    let down = visual
        .debug_bounds("audio-event-fade-in-curve-1")
        .unwrap()
        .center();
    let target = point(down.x + px(16.0), down.y + px(24.0));
    visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(target, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(target, MouseButton::Left, Modifiers::default());
    pump(&editor, &mut visual);
    let before_lower = editor.read_with(&visual, |v, _| {
        assert!(v.error.is_none(), "{:?}", v.error);
        let current = v
            .state
            .as_ref()
            .unwrap()
            .project
            .clip(clip)
            .unwrap()
            .audio_events()
            .events[0];
        let shape = current.fade.unwrap().shape();
        let old = original.fade.unwrap().shape();
        assert_eq!(
            (current.start, current.end, current.source_start),
            (original.start, original.end, original.source_start)
        );
        assert_eq!(
            (shape.fade_in(), shape.fade_out()),
            (old.fade_in(), old.fade_out())
        );
        assert_ne!(shape.in_curve(), old.in_curve());
        assert_ne!(shape.in_position(), old.in_position());
        v.state.as_ref().unwrap().project.snapshot()
    });
    visual.simulate_keystrokes("cmd-z");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before_curve)
    });
    visual.simulate_keystrokes("cmd-shift-z");
    pump(&editor, &mut visual);
    let top = "audio-event-fade-in-top-1";
    let original_x = visual.debug_bounds(top).unwrap().center().x;
    let down = visual
        .debug_bounds("audio-event-fade-in-bottom-1")
        .unwrap()
        .center();
    let target = point(down.x + px(24.0), down.y);
    visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(target, MouseButton::Left, Modifiers::default());
    repaint(&mut visual, &editor);
    let preview_x = visual.debug_bounds(top).unwrap().center().x;
    visual.simulate_mouse_up(target, MouseButton::Left, Modifiers::default());
    pump(&editor, &mut visual);
    let committed_x = visual.debug_bounds(top).unwrap().center().x;
    for x in [preview_x, committed_x] {
        assert!(f32::from(x - original_x).abs() <= 1.0);
    }
    let (free, snapped) = editor.read_with(&visual, |v, _| {
        let current = v
            .state
            .as_ref()
            .unwrap()
            .project
            .clip(clip)
            .unwrap()
            .audio_events()
            .events[0];
        assert!(current.start > 0);
        assert_eq!(current.source_start, current.start);
        assert_eq!(current.fade.unwrap().source_start(), current.source_start);
        let snapped = v
            .event_snap_position(current.start, v.audio_detail.event.grid == SnapGrid::Off)
            .unwrap();
        assert_ne!(
            current.start, snapped,
            "free lower-knot edit must exercise an off-grid point"
        );
        (current.start, snapped)
    });
    visual.simulate_keystrokes("cmd-z");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before_lower)
    });
    let down = visual
        .debug_bounds("audio-event-fade-in-bottom-1")
        .unwrap()
        .center();
    let target = point(down.x + px(24.0), down.y);
    visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(target, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(
        target,
        MouseButton::Left,
        Modifiers {
            platform: true,
            ..Modifiers::default()
        },
    );
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        assert!(v.error.is_none(), "{:?}", v.error);
        let current = v
            .state
            .as_ref()
            .unwrap()
            .project
            .clip(clip)
            .unwrap()
            .audio_events()
            .events[0];
        assert_eq!(current.start, snapped);
        assert_ne!(current.start, free);
    });
    fade_key(&mut visual, false);
}

#[gpui::test]
fn event_fade_lower_pointer_extremes_clamp_and_recover_without_canonical_edits(
    cx: &mut TestAppContext,
) {
    let (_files, mut visual, editor, _) = open(cx);
    focus_events(&mut visual);
    fade_key(&mut visual, true);
    let before = editor.read_with(&visual, |v, _| v.state.as_ref().unwrap().project.snapshot());
    let down = visual
        .debug_bounds("audio-event-fade-out-bottom-1")
        .unwrap()
        .center();
    visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
    for x in [f32::MAX, -f32::MAX] {
        visual.update(|window, cx| {
            editor.update(cx, |v, cx| {
                assert!(v.update_audio_event_fade_pointer(
                    point(px(x), down.y),
                    false,
                    false,
                    false,
                    window,
                    cx
                ));
                assert!(v.audio_detail.event.gesture.is_some());
                assert!(v.audio_detail.event.pending.is_none());
                assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before);
            })
        });
    }
    visual.simulate_mouse_up(down, MouseButton::Left, Modifiers::default());
    repaint(&mut visual, &editor);
    editor.read_with(&visual, |v, _| {
        assert!(v.audio_detail.event.gesture.is_none());
        assert!(v.audio_detail.event.pending.is_none());
        assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before);
    });
}

#[gpui::test]
fn grouped_fade_handles_use_retained_source_extent_and_keep_release_geometry(
    cx: &mut TestAppContext,
) {
    grouped_event_fade_workflow(cx, false);
}

#[gpui::test]
fn grouped_fade_preview_tracks_cropped_reflected_repeat_through_ack(cx: &mut TestAppContext) {
    grouped_event_fade_workflow(cx, true);
}

fn grouped_event_fade_workflow(cx: &mut TestAppContext, reflected_repeat: bool) {
    use crate::editor::waveform_geometry::painted_clip_waveform_outline;

    let (_files, mut visual, editor, first) = open_fade_fixture(cx);
    let segment = 2_000; // Both the cropped clips and their gap must allow a 1/128 cut.
    let (track, asset, start, length) = editor.read_with(&visual, |v, _| {
        let p = &v.state.as_ref().unwrap().project;
        let c = p.clip(first).unwrap();
        (p.tracks()[0].id(), c.asset(), c.start(), c.duration())
    });
    let command = |visual: &mut VisualTestContext, command| {
        editor.update(visual, |v, _| assert!(v.enqueue(Request::Edit(command))));
        pump(&editor, visual);
    };
    command(
        &mut visual,
        Command::from(hex_project::ClipCommand::PlaceClip {
            track,
            asset,
            start: start + length + segment,
            duration: segment,
            source_offset: 0,
            source_length: segment,
            looping: false,
        }),
    );
    let second = editor.read_with(&visual, |v, _| v.selected_clip.unwrap());
    command(
        &mut visual,
        Command::from(hex_project::ClipCommand::SetAudioClipGain {
            clip: second,
            millidb: -6_000,
        }),
    );
    editor.update(&mut visual, |v, _| {
        assert!(v.enqueue(Request::GroupClips {
            project_generation: v.project_generation,
            revision: v.state.as_ref().unwrap().revision,
            clips: vec![first, second],
        }))
    });
    pump(&editor, &mut visual);
    let group = editor.read_with(&visual, |v, _| v.selected_clip.unwrap());
    command(
        &mut visual,
        Command::from(hex_project::ClipCommand::GroupAudioEventRange {
            clip: group,
            start: length - segment,
            end: length,
        }),
    );
    let range = editor.read_with(&visual, |v, _| v.selected_clip.unwrap());
    let tail = editor.read_with(&visual, |v, _| {
        v.state
            .as_ref()
            .unwrap()
            .project
            .track(track)
            .unwrap()
            .clips()
            .iter()
            .find(|c| c.start() == start + length)
            .unwrap()
            .id()
    });
    command(
        &mut visual,
        Command::from(hex_project::ClipCommand::GroupAudioEventRange {
            clip: tail,
            start: length + segment,
            end: length + 2 * segment,
        }),
    );
    let other = editor.read_with(&visual, |v, _| v.selected_clip.unwrap());
    let removed: Vec<_> = editor.read_with(&visual, |v, _| {
        v.state
            .as_ref()
            .unwrap()
            .project
            .track(track)
            .unwrap()
            .clips()
            .iter()
            .map(|c| c.id())
            .filter(|id| *id != range && *id != other)
            .collect()
    });
    for clip in removed {
        command(
            &mut visual,
            Command::from(hex_project::ClipCommand::RemoveClip(clip)),
        );
    }
    editor.update(&mut visual, |v, _| {
        assert!(v.enqueue(Request::GroupClips {
            project_generation: v.project_generation,
            revision: v.state.as_ref().unwrap().revision,
            clips: vec![range, other],
        }))
    });
    pump(&editor, &mut visual);
    let group = editor.read_with(&visual, |v, _| v.selected_clip.unwrap());
    if reflected_repeat {
        let (start, duration) = editor.read_with(&visual, |v, _| {
            let clip = v.state.as_ref().unwrap().project.clip(group).unwrap();
            (clip.start(), clip.duration())
        });
        for edit in [
            Command::from(hex_project::ClipCommand::ResizeAudioClipView {
                clip: group,
                operation: hex_project::AudioViewResizeOperation::RepeatOuterEnd {
                    project_frame: start + 2 * duration,
                },
            }),
            Command::from(hex_project::ClipCommand::ReverseClips(vec![group])),
            Command::from(hex_project::ClipCommand::TrimClipEdge {
                clip: group,
                edge: hex_project::TrimEdge::Left,
                frame: start + 137,
            }),
        ] {
            command(&mut visual, edit);
        }
    }
    editor.update(&mut visual, |v, cx| {
        assert!(v.error.is_none(), "{:?}", v.error);
        let clip = v.state.as_ref().unwrap().project.clip(group).unwrap();
        let root = clip.audio_event_root();
        let event = clip.audio_events().events[0];
        assert!(event.source_start > root.domain.clock.length());
        v.viewport = Some(Viewport {
            start: clip.start(),
            length: clip.duration(),
        });
        v.audio_detail.event.viewport = None;
        v.audio_detail.event.grid = SnapGrid::Off;
        cx.notify();
    });
    repaint(&mut visual, &editor);
    let outlines = |visual: &mut VisualTestContext| {
        refresh_fade_paint(visual, &editor);
        let thumb = painted_clip_waveform_outline(&editor, visual, group);
        let events = ["audio-event-waveform-1", "audio-event-waveform-2"].map(|selector| {
            let bounds = visual
                .debug_bounds(selector)
                .expect("painted grouped event");
            editor.read_with(visual, |view, _| {
                view.audio_detail
                    .waveform_geometry_cache
                    .borrow()
                    .painted_waveforms()
                    .iter()
                    .rev()
                    .find(|paint| paint.bounds == bounds)
                    .unwrap()
                    .outline_fingerprint
            })
        });
        (thumb, events)
    };
    let original = outlines(&mut visual);
    focus_events(&mut visual);
    fade_key(&mut visual, true);
    let before = editor.read_with(&visual, |v, _| v.state.as_ref().unwrap().project.snapshot());
    let down = visual
        .debug_bounds("audio-event-fade-in-top-1")
        .expect("handles for a retained source beyond container extent")
        .center();
    let target = point(down.x + px(36.0), down.y);
    visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(target, MouseButton::Left, Modifiers::default());
    repaint(&mut visual, &editor);
    let held = visual.debug_bounds("audio-event-fade-in-top-1").unwrap();
    assert!(held.center().x > down.x + px(8.0));
    let preview = outlines(&mut visual);
    assert_ne!(
        preview.0, original.0,
        "the Arrangement waveform follows the held grouped fade"
    );
    assert_ne!(
        preview.1[0], original.1[0],
        "the selected child waveform follows the held fade"
    );
    assert_eq!(
        preview.1[1], original.1[1],
        "the neighboring child keeps its own waveform"
    );
    visual.simulate_mouse_up(target, MouseButton::Left, Modifiers::default());
    fade_key(&mut visual, false);
    let terminal = take_event_terminal(&mut visual, &editor, "grouped fade");
    for _ in 0..3 {
        assert_eq!(outlines(&mut visual), preview);
        assert_eq!(visual.debug_bounds("audio-event-fade-in-top-1"), Some(held));
    }
    editor.read_with(&visual, |v, _| {
        assert!(v.audio_detail.event.pending.is_some());
        assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before);
    });
    editor.update(&mut visual, |v, cx| {
        v.receive(terminal);
        cx.notify();
    });
    assert_eq!(outlines(&mut visual), preview);
    pump(&editor, &mut visual);
    repaint(&mut visual, &editor);
    assert_eq!(visual.debug_bounds("audio-event-fade-in-top-1"), Some(held));
    assert_eq!(outlines(&mut visual), preview);
    let accepted = editor.read_with(&visual, |v, _| {
        assert!(v.error.is_none(), "{:?}", v.error);
        assert!(v.audio_detail.event.pending.is_none());
        let event = v
            .state
            .as_ref()
            .unwrap()
            .project
            .clip(group)
            .unwrap()
            .audio_events()
            .events[0];
        let fade = event.fade.unwrap();
        assert_eq!(fade.source_start(), event.source_start);
        assert!(fade.shape().fade_in() > 0);
        v.state.as_ref().unwrap().project.snapshot()
    });
    editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Undo)));
    pump(&editor, &mut visual);
    assert_eq!(outlines(&mut visual), original);
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before)
    });
    editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Redo)));
    pump(&editor, &mut visual);
    assert_eq!(outlines(&mut visual), preview);
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.state.as_ref().unwrap().project.snapshot(), accepted)
    });
    focus_events(&mut visual);
    fade_key(&mut visual, true);
    let down = visual
        .debug_bounds("audio-event-fade-in-top-1")
        .unwrap()
        .center();
    let target = point(down.x - px(18.0), down.y);
    visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(target, MouseButton::Left, Modifiers::default());
    repaint(&mut visual, &editor);
    assert_ne!(outlines(&mut visual).0, preview.0);
    visual.simulate_keystrokes("escape");
    visual.simulate_mouse_up(target, MouseButton::Left, Modifiers::default());
    fade_key(&mut visual, false);
    repaint(&mut visual, &editor);
    assert_eq!(outlines(&mut visual), preview);
    editor.read_with(&visual, |v, _| {
        assert!(v.audio_detail.event.pending.is_none());
        assert_eq!(v.state.as_ref().unwrap().project.snapshot(), accepted);
    });
}

#[gpui::test]
fn held_f_keeps_authored_fade_knots_aligned_in_an_offset_loop(cx: &mut TestAppContext) {
    for (looping, warped) in [(true, false), (false, false), (true, true), (false, true)] {
        let (files, mut visual, editor, clip) = open(cx);
        if warped {
            editor.update(&mut visual, |v, _| {
                let p = &v.state.as_ref().unwrap().project;
                let settings = hex_project::default_audio_warp(
                    p.clip(clip).unwrap(),
                    p.tempo_map(),
                    hex_project::WarpMode::RePitch,
                )
                .unwrap();
                assert!(v.enqueue(Request::Edit(Command::from(
                    hex_project::ClipCommand::SetAudioClipWarp {
                        clip,
                        settings: Some(settings)
                    }
                ))));
            });
            pump(&editor, &mut visual);
        }
        let length = editor.read_with(&visual, |v, _| {
            v.state
                .as_ref()
                .unwrap()
                .project
                .clip(clip)
                .unwrap()
                .audio_event_root()
                .domain
                .clock
                .length()
        });
        let shape = hex_project::ClipFade::new(
            length,
            0,
            length * 5 / 8,
            length / 3 + if warped { 17 } else { 0 },
        )
        .unwrap()
        .with_shape(0, 0, 200, -200)
        .unwrap()
        .with_curve_positions(300, 700)
        .unwrap();
        edit(
            &mut visual,
            &editor,
            clip,
            AudioEventEdit::SetFade {
                event: 1,
                fade: Some(hex_project::AudioEventFade::new(0, shape).unwrap()),
            },
        );
        let track = editor.read_with(&visual, |v, _| {
            v.state.as_ref().unwrap().project.tracks()[0].id()
        });
        for command in [
            Command::from(hex_project::ClipCommand::MoveClip {
                clip,
                track,
                start: 96_000,
            }),
            Command::from(hex_project::ClipCommand::ResizeAudioClipView {
                clip,
                operation: hex_project::AudioViewResizeOperation::CycleRange {
                    start: length / 4,
                    end: length * 3 / 4,
                    looping,
                },
            }),
        ] {
            editor.update(&mut visual, |v, _| {
                assert!(v.enqueue(Request::Edit(command)))
            });
            pump(&editor, &mut visual);
        }
        focus_events(&mut visual);
        // Exercise the same retained source coordinates in a scrolled/zoomed
        // editor; placement position and loop repetition do not own this view.
        editor.update(&mut visual, |v, cx| {
            v.audio_detail.event.viewport = Some(Viewport {
                start: 12_000,
                length: 72_000,
            });
            cx.notify();
        });
        repaint(&mut visual, &editor);
        let baseline_pcm = editor.read_with(&visual, |v, _| render_accepted_event(v, clip));
        let (before, middle) = editor.read_with(&visual, |v, _| {
            let p = &v.state.as_ref().unwrap().project;
            let c = p.clip(clip).unwrap();
            assert_eq!(c.start(), 96_000);
            let projection = hex_project::AudioViewProjection::new(c, p.tempo_map()).unwrap();
            assert_eq!(projection.play_start_position().unwrap(), Some(length / 4));
            assert_eq!(projection.occurrence_count() >= 2, looping);
            let events = c.editable_audio_events().unwrap();
            // Cycle markers affect playback only. Both Once and Repeat keep
            // the entire source event editable across the offset boundaries.
            let [middle] = events.events.as_slice() else {
                panic!("cycle markers must retain one unsplit event");
            };
            assert_eq!((middle.start, middle.end), (0, length));
            assert_eq!(middle.source_start, 0);
            assert_eq!(middle.fade.unwrap().source_start(), 0);
            assert_eq!(
                middle.fade.unwrap().shape(),
                shape,
                "crop retains the authored fade domain"
            );
            (p.snapshot(), middle.id)
        });
        let selector = |side| {
            Box::leak(format!("audio-event-fade-{side}-top-{middle}").into_boxed_str())
                as &'static str
        };
        let incoming = selector("in");
        let outgoing = selector("out");
        let old = [
            visual.debug_bounds(incoming).unwrap(),
            visual.debug_bounds(outgoing).unwrap(),
        ];
        fade_key(&mut visual, true);
        assert_eq!(
            visual.debug_bounds(incoming),
            Some(old[0]),
            "F is view-only; the retained incoming knot must not reanchor into the loop window"
        );
        assert_eq!(
            visual.debug_bounds(outgoing),
            Some(old[1]),
            "the outgoing knot must still align with its authored source curve"
        );
        editor.read_with(&visual, |v, _| {
            assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before)
        });
        fade_key(&mut visual, false);
        assert_eq!(visual.debug_bounds(incoming), Some(old[0]));
        assert_eq!(visual.debug_bounds(outgoing), Some(old[1]));

        // Hit the actual retained knot and edit just its incoming endpoint. The
        // outgoing law/domain must survive, including fractional beat coordinates.
        fade_key(&mut visual, true);
        let down = old[0].center();
        let target = point(down.x - px(18.0), down.y);
        visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(target, MouseButton::Left, Modifiers::default());
        repaint(&mut visual, &editor);
        let preview = visual.debug_bounds(incoming).unwrap();
        assert!(
            preview.center().x < down.x - px(8.0),
            "looping={looping} warped={warped}: {preview:?} from {down:?}"
        );
        visual.simulate_mouse_up(target, MouseButton::Left, Modifiers::default());
        fade_key(&mut visual, false);
        for _ in 0..3 {
            repaint(&mut visual, &editor);
            assert_eq!(visual.debug_bounds(incoming), Some(preview));
        }
        editor.read_with(&visual, |v, _| {
            assert!(v.audio_detail.event.pending.is_some());
            assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before);
        });
        pump(&editor, &mut visual);
        repaint(&mut visual, &editor);
        assert_eq!(visual.debug_bounds(incoming), Some(preview));
        let accepted = editor.read_with(&visual, |v, _| {
            assert!(v.error.is_none(), "{:?}", v.error);
            let p = &v.state.as_ref().unwrap().project;
            let event = p
                .clip(clip)
                .unwrap()
                .audio_events()
                .events
                .iter()
                .find(|e| e.id == middle)
                .copied()
                .unwrap();
            let fade = event.fade.unwrap();
            assert_eq!(fade.source_start(), 0);
            assert_eq!(fade.shape().span(), length);
            assert!(fade.shape().fade_in() < shape.fade_in());
            assert_eq!(
                fade.shape().fade_out(),
                shape.fade_out(),
                "editing the incoming knot must preserve the exact outgoing beat coordinates"
            );
            assert_eq!(fade.shape().in_curve(), shape.in_curve());
            assert_eq!(fade.shape().out_curve(), shape.out_curve());
            assert_eq!(fade.shape().in_position(), shape.in_position());
            assert_eq!(fade.shape().out_position(), shape.out_position());
            p.snapshot()
        });
        editor.read_with(&visual, |v, _| {
            let pcm = render_accepted_event(v, clip);
            assert_ne!(
                &pcm[..24_000],
                &baseline_pcm[..24_000],
                "incoming edit must change audible source samples"
            );
            assert_eq!(
                &pcm[40_000..48_000],
                &baseline_pcm[40_000..48_000],
                "outgoing source envelope must remain sample exact"
            );
            if looping {
                assert_eq!(
                    &pcm[..48_000],
                    &pcm[48_000..96_000],
                    "repeated occurrences read the same edited source envelope"
                );
            }
        });
        editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Undo)));
        pump(&editor, &mut visual);
        editor.read_with(&visual, |v, _| {
            assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before)
        });
        editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Redo)));
        pump(&editor, &mut visual);
        editor.read_with(&visual, |v, _| {
            assert_eq!(v.state.as_ref().unwrap().project.snapshot(), accepted)
        });
        let path = files.root().join("retained-fade.hex");
        editor.update(&mut visual, |v, _| {
            assert!(v.enqueue(Request::SaveNew(path.clone())))
        });
        pump(&editor, &mut visual);
        editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Open(path))));
        pump(&editor, &mut visual);
        editor.read_with(&visual, |v, _| {
            assert!(v.error.is_none(), "{:?}", v.error);
            assert_eq!(v.state.as_ref().unwrap().project.snapshot(), accepted);
        });
    }
}

#[gpui::test]
fn cmd_alt_f_fits_the_focused_event_selection_and_cmd_f_always_searches(cx: &mut TestAppContext) {
    let (_files, mut visual, editor, clip) = open(cx);
    editor.update(&mut visual, |v, _| {
        v.audio_detail.event.grid = SnapGrid::Off
    });
    focus_events(&mut visual);
    select(&mut visual, 0.125, 0.0);
    let (start, end, before) = editor.read_with(&visual, |v, _| {
        let (start, end) = v.audio_loop_time_selection().unwrap();
        assert_eq!(start, 0);
        assert!(end > 0 && end < 96_000);
        (start, end, v.state.as_ref().unwrap().project.snapshot())
    });
    // Global Cmd+F always opens browser search even when an audio-event selection is active.
    visual.simulate_keystrokes("cmd-f");
    visual.run_until_parked();
    visual.update(|window, cx| {
        assert!(
            editor
                .read(cx)
                .browser
                .search
                .read(cx)
                .focus_handle()
                .is_focused(window),
            "cmd-f must focus browser search from audio event selection"
        );
    });
    editor.read_with(&visual, |v, _| {
        assert!(v.test_probes.last_enqueued_edit.is_none());
        assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before);
    });
    visual.update(|window, cx| editor.read(cx).audio_detail.focus.focus(window));
    visual.run_until_parked();
    visual.simulate_keystrokes("cmd-alt-f");
    editor.read_with(&visual, |v, _| assert!(matches!((v.test_probes.last_enqueued_edit).as_ref().and_then(|c| c.as_clip()).cloned(),
        Some(hex_project::ClipCommand::CreateAudioEventFades { clip: id, start: a, end: b }) if id == clip && (a,b) == (start,end))));
    for _ in 0..3 {
        repaint(&mut visual, &editor);
        editor.read_with(&visual, |v, _| {
            assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before)
        });
    }
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        assert!(v.error.is_none(), "{:?}", v.error);
        let event = v
            .state
            .as_ref()
            .unwrap()
            .project
            .clip(clip)
            .unwrap()
            .audio_events()
            .events[0];
        assert_eq!(event.fade.unwrap().shape().fade_in(), end - start);
        assert_eq!(v.audio_loop_time_selection(), Some((start, end)));
    });
    visual.simulate_keystrokes("cmd-z");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before)
    });
}
#[path = "pointer_tests.rs"]
mod pointer_tests;

#[gpui::test]
fn event_body_edges_paint_time_without_trimming(cx: &mut TestAppContext) {
    let (_files, mut visual, editor, clip) = open(cx);
    edit(
        &mut visual,
        &editor,
        clip,
        AudioEventEdit::Split { at: 48_000 },
    );
    let first = visual.debug_bounds("audio-event-1").unwrap();
    let before = editor.update(&mut visual, |view, _| {
        view.audio_detail.event.grid = SnapGrid::Off;
        view.state.as_ref().unwrap().project.snapshot()
    });
    for side in [-1.0, 1.0] {
        for y in [
            first.top() + px(16.),
            first.center().y,
            first.bottom() - px(6.),
        ] {
            let down = point(first.right() + px(side * 2.), y);
            let end = point(down.x + px(side * 60.), y);
            visual.simulate_mouse_move(down, None, Modifiers::default());
            visual.run_until_parked();
            assert_eq!(
                visual.rendered_cursor_style(),
                Some(gpui::CursorStyle::Arrow)
            );
            visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
            editor.read_with(&visual, |v, _| {
                assert!(
                    matches!(
                        v.audio_detail.event.gesture.as_ref().map(|g| &g.kind),
                        Some(Kind::Select)
                    ),
                    "{down:?}"
                );
            });
            visual.simulate_mouse_move(end, MouseButton::Left, Modifiers::default());
            visual.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
            visual.run_until_parked();
            editor.read_with(&visual, |v, _| {
                assert!(
                    v.audio_detail.event.range.is_some_and(|(a, b)| a < b),
                    "{down:?}"
                );
                assert!(v.audio_detail.event.pending.is_none());
                assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before);
            });
        }
    }
}

#[gpui::test]
fn held_two_selects_audio_event_edges_without_editing_source(cx: &mut TestAppContext) {
    let (_files, mut visual, editor, _clip) = open(cx);
    focus_events(&mut visual);
    let event = visual.debug_bounds("audio-event-1").unwrap();
    let down = point(event.left() + px(2.), event.top() + px(8.));
    let end = point(down.x + px(70.), down.y);
    let before = editor.read_with(&visual, |v, _| v.state.as_ref().unwrap().project.snapshot());
    visual.simulate_mouse_move(down, None, Modifiers::default());
    visual.run_until_parked();
    let key = gpui::Keystroke::parse("2").unwrap();
    visual.simulate_event(gpui::KeyDownEvent {
        keystroke: key.clone(),
        is_held: false,
    });
    visual.run_until_parked();
    assert_eq!(
        visual.rendered_cursor_style(),
        Some(gpui::CursorStyle::IBeam)
    );
    visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    assert_eq!(
        visual.rendered_cursor_style(),
        Some(gpui::CursorStyle::IBeam)
    );
    visual.simulate_event(gpui::KeyUpEvent { keystroke: key });
    visual.run_until_parked();
    assert_ne!(
        visual.rendered_cursor_style(),
        Some(gpui::CursorStyle::IBeam)
    );
    visual.simulate_mouse_move(end, Some(MouseButton::Left), Modifiers::default());
    visual.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        let (start, end) = v.audio_detail.event.range.unwrap();
        assert!(end > start);
        assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before);
    });
}

#[path = "play_start_tests.rs"]
mod saved_start_tests;

#[gpui::test]
fn pending_event_activation_immediately_controls_warp_marker_visibility(cx: &mut TestAppContext) {
    let (_files, mut visual, editor, clip) = open(cx);
    editor.update(&mut visual, |v, _| {
        let mut settings = v
            .state
            .as_ref()
            .unwrap()
            .project
            .audio_warp_settings_for_enable(clip)
            .unwrap();
        assert!(settings.insert_marker(24000).unwrap());
        assert!(v.enqueue(Request::Edit(Command::from(
            hex_project::ClipCommand::SetAudioClipWarp {
                clip,
                settings: Some(settings)
            }
        ))));
    });
    pump(&editor, &mut visual);
    assert!(visual.debug_bounds("audio-event-warp-marker").is_some());
    for active in [false, true] {
        editor.update(&mut visual, |v, cx| {
            v.event_commit(AudioEventEdit::SetActive {
                events: vec![1],
                active,
            });
            assert!(v.audio_detail.event.pending.is_some());
            cx.notify();
        });
        let receipt = take_event_terminal(&mut visual, &editor, "warp activation");
        assert!(receipt.error.is_none());
        repaint(&mut visual, &editor);
        assert_eq!(
            visual.debug_bounds("audio-event-warp-marker").is_some(),
            active,
            "marker ignored the displayed activation until the worker receipt"
        );
        editor.update(&mut visual, |v, cx| {
            v.receive(receipt);
            cx.notify();
        });
        visual.run_until_parked();
        assert_eq!(
            visual.debug_bounds("audio-event-warp-marker").is_some(),
            active
        );
    }
}

#[gpui::test]
fn event_warp_marker_drag_keeps_its_release_position_and_roundtrips(cx: &mut TestAppContext) {
    let (files, mut visual, editor, clip) = open(cx);
    editor.update(&mut visual, |view, cx| {
        view.audio_detail.event.grid = SnapGrid::Off;
        cx.notify();
    });
    visual.run_until_parked();
    let event = visual.debug_bounds("audio-event-1").unwrap();
    let down = point(
        event.left() + event.size.width * 0.25,
        event.top() + px(4.0),
    );
    visual.simulate_event(gpui::MouseDownEvent {
        button: MouseButton::Left,
        position: down,
        click_count: 2,
        ..Default::default()
    });
    visual.simulate_mouse_up(down, MouseButton::Left, Modifiers::default());
    pump(&editor, &mut visual);
    let map = |view: &EditorView| {
        view.state
            .as_ref()
            .unwrap()
            .project
            .clip(clip)
            .unwrap()
            .audio_edit()
            .unwrap()
            .domain
            .warp
            .clone()
            .unwrap()
    };
    let before = editor.read_with(&visual, |view, _| map(view));
    assert_eq!(before.markers.len(), 3);
    assert!(before.markers[1].source_frame.abs_diff(24_000) < 8);

    let handle = visual.debug_bounds("audio-event-warp-marker").unwrap();
    let target = point(
        handle.center().x + event.size.width * 0.12,
        handle.center().y,
    );
    visual.simulate_mouse_down(handle.center(), MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(target, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    let held = visual.debug_bounds("audio-event-warp-marker").unwrap();
    assert!(held.left() > handle.left() + px(10.0));
    visual.simulate_mouse_up(target, MouseButton::Left, Modifiers::default());

    let terminal = take_event_terminal(&mut visual, &editor, "warp marker move");
    assert!(terminal.error.is_none(), "{:?}", terminal.error);
    for _ in 0..3 {
        repaint(&mut visual, &editor);
        assert_eq!(visual.debug_bounds("audio-event-warp-marker"), Some(held));
        editor.read_with(&visual, |view, _| assert_eq!(map(view), before));
    }
    editor.update(&mut visual, |view, cx| {
        view.receive(terminal);
        cx.notify();
    });
    visual.run_until_parked();
    assert_eq!(visual.debug_bounds("audio-event-warp-marker"), Some(held));
    let after = editor.read_with(&visual, |view, _| map(view));
    assert_eq!(
        after.markers[1].source_frame,
        before.markers[1].source_frame
    );
    assert!(after.markers[1].beat > before.markers[1].beat);
    assert_eq!(after.markers[0], before.markers[0]);
    assert_eq!(after.markers[2], before.markers[2]);

    for (request, expected) in [(Request::Undo, &before), (Request::Redo, &after)] {
        editor.update(&mut visual, |view, _| assert!(view.enqueue(request)));
        pump(&editor, &mut visual);
        editor.read_with(&visual, |view, _| assert_eq!(map(view), *expected));
    }
    let saved = files.root().join("event-warp-markers.hex");
    for request in [Request::SaveNew(saved.clone()), Request::Open(saved)] {
        editor.update(&mut visual, |view, _| assert!(view.enqueue(request)));
        pump(&editor, &mut visual);
    }
    editor.read_with(&visual, |view, _| assert_eq!(map(view), after));
}

#[gpui::test]
fn dragging_a_split_event_warp_marker_retimes_only_the_selected_half(cx: &mut TestAppContext) {
    let (files, mut visual, editor, clip) = open(cx);
    let mut settings = editor.read_with(&visual, |view, _| {
        view.state
            .as_ref()
            .unwrap()
            .project
            .audio_warp_settings_for_enable(clip)
            .unwrap()
    });
    assert!(settings.insert_marker(24_000).unwrap());
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(Request::Edit(Command::from(
            hex_project::ClipCommand::SetAudioClipWarp {
                clip,
                settings: Some(settings.clone()),
            }
        ))));
    });
    pump(&editor, &mut visual);
    let marker = visual.debug_bounds("audio-event-warp-marker").unwrap();
    let split = editor.read_with(&visual, |view, _| {
        let clip = view.state.as_ref().unwrap().project.clip(clip).unwrap();
        clip.audio_edit().unwrap().domain.clock.length() / 2
    });
    edit(
        &mut visual,
        &editor,
        clip,
        AudioEventEdit::Split { at: split },
    );
    let first_id = editor.read_with(&visual, |view, _| {
        view.state
            .as_ref()
            .unwrap()
            .project
            .clip(clip)
            .unwrap()
            .audio_events()
            .events[0]
            .id
    });
    let fade = hex_project::AudioEventFade::new(
        0,
        hex_project::ClipFade::new(split, 0, split / 8, split / 8).unwrap(),
    )
    .unwrap();
    edit(
        &mut visual,
        &editor,
        clip,
        AudioEventEdit::SetFade {
            event: first_id,
            fade: Some(fade),
        },
    );
    let before = editor.update(&mut visual, |view, cx| {
        let project = &view.state.as_ref().unwrap().project;
        let events = project.clip(clip).unwrap().audio_events();
        let [first, second] = events.events.as_slice() else {
            panic!("two split events");
        };
        assert_eq!((first.source, second.source), (0, 0));
        assert_eq!(first.end, second.start);
        assert_eq!(second.source_start, split);
        assert_eq!(first.fade, Some(fade));
        assert_eq!(
            project
                .clip(clip)
                .unwrap()
                .audio_edit()
                .unwrap()
                .domain
                .warp
                .as_ref(),
            Some(&settings)
        );
        view.audio_detail.event.selected = Some(first.id);
        view.audio_detail.event.grid = SnapGrid::Off;
        cx.notify();
        events
    });
    visual.run_until_parked();
    let handle = visual
        .debug_bounds("audio-event-warp-marker")
        .expect("the selected split event must keep its authored warp marker");
    assert_eq!(handle.center().x, marker.center().x);

    let target = point(handle.center().x + px(24.0), handle.center().y);
    visual.simulate_mouse_down(handle.center(), MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(target, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    let held = visual.debug_bounds("audio-event-warp-marker").unwrap();
    assert!(held.center().x > handle.center().x + px(12.0));
    visual.simulate_mouse_up(target, MouseButton::Left, Modifiers::default());
    let terminal = take_event_terminal(&mut visual, &editor, "split warp marker move");
    assert!(terminal.error.is_none(), "{:?}", terminal.error);
    let events = |view: &EditorView| {
        let project = &view.state.as_ref().unwrap().project;
        let clip = project.clip(clip).unwrap();
        assert_eq!(
            clip.audio_edit().unwrap().domain.warp.as_ref(),
            Some(&settings),
            "the original live source still owns the unchanged warp map"
        );
        clip.audio_events()
    };
    repaint(&mut visual, &editor);
    assert_eq!(visual.debug_bounds("audio-event-warp-marker"), Some(held));
    editor.read_with(&visual, |view, _| assert_eq!(events(view), before));
    editor.update(&mut visual, |view, cx| {
        view.receive(terminal);
        cx.notify();
    });
    visual.run_until_parked();
    assert_eq!(visual.debug_bounds("audio-event-warp-marker"), Some(held));
    let after = editor.read_with(&visual, |view, _| events(view));
    assert_ne!(after, before);
    assert_eq!(
        AudioEvent {
            source: before.events[0].source,
            ..after.events[0]
        },
        before.events[0],
        "marker edits preserve the selected interval, source window and fade"
    );
    assert_eq!(after.events[1..], before.events[1..]);
    editor.read_with(&visual, |view, _| {
        use crate::editor::waveform_geometry::WaveformMapping;

        let state = view.state.as_ref().unwrap();
        let clip = state.project.clip(clip).unwrap();
        let waveform = view.resolve_audio_waveform_source(
            state,
            clip,
            clip.start(),
            clip.start() + clip.duration(),
        );
        assert!(
            matches!(
                waveform,
                Some((_, WaveformMapping::MusicalEventFade { .. }))
            ),
            "the Arrangement lane paints the accepted musical event sources"
        );
    });
    for (request, expected) in [(Request::Undo, &before), (Request::Redo, &after)] {
        editor.update(&mut visual, |view, _| assert!(view.enqueue(request)));
        pump(&editor, &mut visual);
        editor.read_with(&visual, |view, _| assert_eq!(&events(view), expected));
    }
    let saved = files.root().join("split-event-warp-marker.hex");
    for request in [Request::SaveNew(saved.clone()), Request::Open(saved)] {
        editor.update(&mut visual, |view, _| assert!(view.enqueue(request)));
        pump(&editor, &mut visual);
    }
    editor.read_with(&visual, |view, _| assert_eq!(events(view), after));
}

#[gpui::test]
fn grouped_event_warp_marker_drag_forks_only_the_selected_source(cx: &mut TestAppContext) {
    cx.update(hex_widgets::bind_numeric_control_keys);
    let (files, mut visual, editor, first) = open(cx);
    let (track, asset, end, mut warp) = editor.read_with(&visual, |view, _| {
        let project = &view.state.as_ref().unwrap().project;
        let clip = project.clip(first).unwrap();
        (
            project.tracks()[0].id(),
            clip.asset(),
            clip.start() + clip.duration(),
            project.audio_warp_settings_for_enable(first).unwrap(),
        )
    });
    assert!(warp.insert_marker(24_000).unwrap());
    for command in [
        Command::from(hex_project::ClipCommand::SetAudioClipWarp {
            clip: first,
            settings: Some(warp.clone()),
        }),
        Command::from(hex_project::ClipCommand::PlaceClip {
            track,
            asset,
            start: end + 1_000,
            duration: 2_000,
            source_offset: 0,
            source_length: 2_000,
            looping: false,
        }),
    ] {
        editor.update(&mut visual, |view, _| {
            assert!(view.enqueue(Request::Edit(command)));
        });
        pump(&editor, &mut visual);
    }
    let second = editor.read_with(&visual, |view, _| view.selected_clip.unwrap());
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(Request::GroupClips {
            project_generation: view.project_generation,
            revision: view.state.as_ref().unwrap().revision,
            clips: vec![first, second],
        }));
    });
    pump(&editor, &mut visual);
    let group = editor.read_with(&visual, |view, _| view.selected_clip.unwrap());
    edit(
        &mut visual,
        &editor,
        group,
        AudioEventEdit::Split { at: 48_000 },
    );
    let events = |view: &EditorView| {
        view.state
            .as_ref()
            .unwrap()
            .project
            .clip(group)
            .unwrap()
            .audio_events()
    };
    let before = editor.read_with(&visual, |view, _| events(view));
    assert_eq!(before.events.len(), 3);
    let selected = before.events[0];
    let sibling = before.events[1];
    assert_ne!(selected.source, 0);
    assert_eq!(selected.source, sibling.source);
    let source = |events: &hex_project::AudioEvents, id| {
        events
            .sources
            .iter()
            .find(|source| source.id == id)
            .unwrap()
            .clone()
    };
    let shared = source(&before, selected.source);
    assert_eq!(
        shared.clip.audio_edit().unwrap().domain.warp.as_ref(),
        Some(&warp)
    );
    editor.update(&mut visual, |view, cx| {
        view.selected_clip = Some(group);
        view.audio_detail.clip_view_open = true;
        view.audio_detail.event.selected = Some(selected.id);
        view.audio_detail.event.grid = SnapGrid::Off;
        cx.notify();
    });
    visual.run_until_parked();
    let handle = visual
        .debug_bounds("audio-event-warp-marker")
        .expect("the selected grouped event must expose its authored warp marker");
    assert!(visual.debug_bounds("audio-clip-pitch-knob").is_some());
    let bounds = visual.debug_bounds("audio-event-1").unwrap();
    let target = point(
        handle.center().x + bounds.size.width * 0.10,
        handle.center().y,
    );
    visual.simulate_mouse_down(handle.center(), MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(target, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    let held = visual.debug_bounds("audio-event-warp-marker").unwrap();
    assert!(held.center().x > handle.center().x + px(5.0));
    visual.simulate_mouse_up(target, MouseButton::Left, Modifiers::default());
    let terminal = take_event_terminal(&mut visual, &editor, "grouped warp marker move");
    assert!(terminal.error.is_none(), "{:?}", terminal.error);
    for _ in 0..2 {
        repaint(&mut visual, &editor);
        assert_eq!(visual.debug_bounds("audio-event-warp-marker"), Some(held));
        editor.read_with(&visual, |view, _| assert_eq!(events(view), before));
    }
    editor.update(&mut visual, |view, cx| {
        view.receive(terminal);
        cx.notify();
    });
    visual.run_until_parked();
    assert_eq!(visual.debug_bounds("audio-event-warp-marker"), Some(held));
    let after = editor.read_with(&visual, |view, _| events(view));
    let edited = after.events[0];
    assert_ne!(edited.source, selected.source);
    assert_eq!(
        hex_project::AudioEvent {
            source: selected.source,
            ..edited
        },
        selected
    );
    assert_eq!(after.events[1..], before.events[1..]);
    assert_eq!(source(&after, shared.id), shared);
    let fork = source(&after, edited.source);
    assert_eq!(fork.tempo, shared.tempo);
    assert_eq!(fork.clip.duration(), shared.clip.duration());
    let updated = fork
        .clip
        .audio_edit()
        .unwrap()
        .domain
        .warp
        .as_ref()
        .unwrap();
    assert_eq!(updated.markers[0], warp.markers[0]);
    assert_eq!(
        updated.markers[1].source_frame,
        warp.markers[1].source_frame
    );
    assert!(updated.markers[1].beat > warp.markers[1].beat);
    assert_eq!(updated.markers[2], warp.markers[2]);

    for (request, expected) in [(Request::Undo, &before), (Request::Redo, &after)] {
        editor.update(&mut visual, |view, _| assert!(view.enqueue(request)));
        pump(&editor, &mut visual);
        editor.read_with(&visual, |view, _| assert_eq!(&events(view), expected));
    }
    editor.update(&mut visual, |view, cx| {
        view.audio_detail.event.selected = Some(selected.id);
        cx.notify();
    });
    visual.run_until_parked();
    let value = visual
        .debug_bounds("audio-clip-pitch-value")
        .unwrap()
        .center();
    visual.simulate_click(value, Modifiers::default());
    visual.simulate_keystrokes("cmd-a");
    visual.simulate_input("700");
    visual.simulate_keystrokes("enter");
    pump(&editor, &mut visual);
    let pitched = editor.read_with(&visual, |view, _| events(view));
    assert_eq!(
        source(&pitched, edited.source)
            .clip
            .audio_event_root()
            .domain
            .pitch_cents,
        700
    );
    assert_eq!(source(&pitched, shared.id), shared);
    let mode = visual
        .debug_bounds("audio-clip-warp-mode-2")
        .unwrap()
        .center();
    visual.simulate_click(mode, Modifiers::default());
    pump(&editor, &mut visual);
    let after = editor.read_with(&visual, |view, _| events(view));
    let processed = source(&after, edited.source).clip.audio_event_root();
    let settings = processed.domain.warp.as_ref().unwrap();
    assert_eq!(settings.mode, hex_project::WarpMode::Tones { grain_ms: 40 });
    assert_eq!(settings.markers, updated.markers);
    assert_eq!(source(&after, shared.id), shared);
    let saved = files.root().join("grouped-event-warp-marker.hex");
    for request in [Request::SaveNew(saved.clone()), Request::Open(saved)] {
        editor.update(&mut visual, |view, _| assert!(view.enqueue(request)));
        pump(&editor, &mut visual);
    }
    editor.read_with(&visual, |view, _| assert_eq!(events(view), after));
}

#[gpui::test]
fn event_fade_shift_fine_drag_stays_continuous_without_a_drag_tooltip(cx: &mut TestAppContext) {
    let (_files, mut visual, editor, clip) = open(cx);
    focus_events(&mut visual);
    fade_key(&mut visual, true);
    assert!(
        visual.debug_bounds("audio-event-fade-shade-1").is_none(),
        "neutral fade-free event must not paint an extraneous fade stroke"
    );
    let down = visual
        .debug_bounds("audio-event-fade-in-top-1")
        .unwrap()
        .center();
    visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();

    let mid = point(down.x + px(50.0), down.y);
    visual.simulate_mouse_move(mid, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    assert!(
        visual.debug_bounds("audio-event-fade-readout-1").is_none(),
        "drag leaves the waveform unobscured"
    );
    let read_fade_in = |v: &EditorView| match v
        .audio_detail
        .event
        .gesture
        .as_ref()
        .and_then(|g| g.operation.as_ref())
    {
        Some(AudioEventEdit::SetFade {
            event: 1,
            fade: Some(f),
        }) => f.shape().fade_in(),
        other => panic!("expected held event fade preview, got {other:?}"),
    };
    let coarse_in = editor.read_with(&visual, |v, _| read_fade_in(v));
    assert!(coarse_in > 0);

    // Engage Shift and drag another 50 px: delta must be ~0.2x without jumping.
    let shift = Modifiers {
        shift: true,
        ..Modifiers::default()
    };
    let end = point(mid.x + px(50.0), down.y);
    visual.simulate_mouse_move(end, MouseButton::Left, shift);
    visual.run_until_parked();
    let fine_in = editor.read_with(&visual, |v, _| read_fade_in(v));
    let fine_delta = fine_in.saturating_sub(coarse_in);
    let expected_fine = (coarse_in as f64 * 0.2).round() as u64;
    assert!(
        fine_delta.abs_diff(expected_fine) <= 2,
        "expected ~0.2x fine step ({expected_fine}), got {fine_delta} (coarse={coarse_in}, fine={fine_in})"
    );

    // Releasing Shift at a stationary pointer must not jump the preview.
    visual.simulate_modifiers_change(Modifiers::default());
    visual.run_until_parked();
    assert_eq!(editor.read_with(&visual, |v, _| read_fade_in(v)), fine_in);

    visual.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        let fade = v
            .state
            .as_ref()
            .unwrap()
            .project
            .clip(clip)
            .unwrap()
            .audio_events()
            .events[0]
            .fade
            .expect("committed event fade")
            .shape();
        assert_eq!(fade.fade_in(), fine_in);
    });
}

#[gpui::test]
fn event_fade_double_click_straightens_bent_curve_and_resets_single_ramp_preserving_peer(
    cx: &mut TestAppContext,
) {
    let (_files, mut visual, editor, clip) = open(cx);
    focus_events(&mut visual);
    // Author a dual-sided fade: user-bent fade-in (non-S-curve) + S-curve fade-out.
    let authored = editor.update(&mut visual, |v, _| {
        let event = v
            .state
            .as_ref()
            .unwrap()
            .project
            .clip(clip)
            .unwrap()
            .audio_events()
            .events[0];
        let base = hex_project::ClipFade::new(event.length(), 0, 12_000, 10_000).unwrap();
        let bent_shape = crate::editor::fade_handles::edited_fade(
            base.with_curve_laws([
                base.straighten_ramp(false).curve_laws()[0],
                hex_project::ClipFade::DEFAULT_S_CURVE,
            ]),
            crate::editor::fade_handles::Handle::InCurve,
            0.0,
            500,
        )
        .unwrap();
        assert!(bent_shape.ramp_is_curved(false));
        assert_ne!(
            bent_shape.curve_laws()[0],
            hex_project::ClipFade::DEFAULT_S_CURVE
        );
        let fade = hex_project::AudioEventFade::new(event.source_start, bent_shape).unwrap();
        v.event_commit(AudioEventEdit::SetFade {
            event: event.id,
            fade: Some(fade),
        });
        fade
    });
    pump(&editor, &mut visual);
    fade_key(&mut visual, true);

    // 1. Double-clicking InCurve straightens the user-bent curve while holding
    // the frozen preview in Pending until worker ACK, preserving fade_out.
    let diamond = visual
        .debug_bounds("audio-event-fade-in-curve-1")
        .unwrap()
        .center();
    visual.simulate_event(gpui::MouseDownEvent {
        position: diamond,
        button: MouseButton::Left,
        modifiers: Modifiers::default(),
        click_count: 2,
        first_mouse: false,
    });
    visual.simulate_mouse_up(diamond, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    editor.read_with(&visual, |v, _| {
        let pending = v
            .audio_detail
            .event
            .pending
            .as_ref()
            .expect("pending straighten");
        let preview = pending.preview.events[0]
            .fade
            .expect("straightened preview")
            .shape();
        assert!(!preview.ramp_is_curved(false));
        assert_eq!(preview.fade_in(), authored.shape().fade_in());
        assert_eq!(preview.fade_out(), authored.shape().fade_out());
        assert_eq!(
            preview.curve_laws()[1],
            hex_project::ClipFade::DEFAULT_S_CURVE
        );
    });
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        let fade = v
            .state
            .as_ref()
            .unwrap()
            .project
            .clip(clip)
            .unwrap()
            .audio_events()
            .events[0]
            .fade
            .unwrap()
            .shape();
        assert!(!fade.ramp_is_curved(false));
        assert_eq!(fade.fade_in(), authored.shape().fade_in());
        assert_eq!(fade.fade_out(), authored.shape().fade_out());
        assert_eq!(fade.curve_laws()[1], hex_project::ClipFade::DEFAULT_S_CURVE);
    });

    // 2. Double-clicking InTop resets ONLY fade_in to 0, preserving fade_out.
    let in_top = visual
        .debug_bounds("audio-event-fade-in-top-1")
        .unwrap()
        .center();
    visual.simulate_event(gpui::MouseDownEvent {
        position: in_top,
        button: MouseButton::Left,
        modifiers: Modifiers::default(),
        click_count: 2,
        first_mouse: false,
    });
    visual.simulate_mouse_up(in_top, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    editor.read_with(&visual, |v, _| {
        let pending = v
            .audio_detail
            .event
            .pending
            .as_ref()
            .expect("pending top reset");
        let preview = pending.preview.events[0]
            .fade
            .expect("fade_out preserved in pending preview")
            .shape();
        assert_eq!(preview.fade_in(), 0);
        assert_eq!(preview.fade_out(), authored.shape().fade_out());
    });
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        let fade = v
            .state
            .as_ref()
            .unwrap()
            .project
            .clip(clip)
            .unwrap()
            .audio_events()
            .events[0]
            .fade
            .expect("fade_out preserved after commit")
            .shape();
        assert_eq!(fade.fade_in(), 0);
        assert_eq!(fade.fade_out(), authored.shape().fade_out());
        assert_eq!(fade.curve_laws()[1], hex_project::ClipFade::DEFAULT_S_CURVE);
    });

    // 3. Double-clicking OutBottom is a no-op and must not wipe fade_out.
    let out_bottom = visual
        .debug_bounds("audio-event-fade-out-bottom-1")
        .unwrap()
        .center();
    visual.simulate_event(gpui::MouseDownEvent {
        position: out_bottom,
        button: MouseButton::Left,
        modifiers: Modifiers::default(),
        click_count: 2,
        first_mouse: false,
    });
    visual.simulate_mouse_up(out_bottom, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    editor.read_with(&visual, |v, _| {
        assert!(v.audio_detail.event.pending.is_none());
        let fade = v
            .state
            .as_ref()
            .unwrap()
            .project
            .clip(clip)
            .unwrap()
            .audio_events()
            .events[0]
            .fade
            .expect("fade_out untouched")
            .shape();
        assert_eq!(fade.fade_out(), authored.shape().fade_out());
    });
}

#[gpui::test]
fn event_fade_sticky_handle_hover_survives_content_top_seam_graze(cx: &mut TestAppContext) {
    let (_files, mut visual, editor, _clip) = open(cx);
    focus_events(&mut visual);
    let event_bounds = visual.debug_bounds("audio-event-1").unwrap();
    // Hover inside event content to reveal fade handles.
    let body = point(event_bounds.center().x, event_bounds.bottom() - px(8.0));
    visual.simulate_mouse_move(body, None, Modifiers::default());
    visual.run_until_parked();
    let knob = visual
        .debug_bounds("audio-event-fade-in-top-1")
        .expect("handles revealed on content hover")
        .center();
    visual.simulate_mouse_move(knob, None, Modifiers::default());
    visual.run_until_parked();
    // Simulate content hover clearing at the CONTENT_TOP seam while handle hover holds.
    editor.update(&mut visual, |v, cx| {
        assert_eq!(
            v.audio_detail.event.fade_handle_hover,
            Some((1, crate::editor::fade_handles::Handle::InTop))
        );
        v.audio_detail.event.fade_hover = None;
        cx.notify();
    });
    visual.run_until_parked();
    assert!(
        visual.debug_bounds("audio-event-fade-in-top-1").is_some(),
        "event fade handle must stay visible while hovered even if content hover clears"
    );
}

#[test]
fn event_fade_adaptive_curve_samples_resolve_short_curved_fade_on_long_event() {
    let mut model =
        hex_project::Editor::new(hex_project::Project::new(48_000).unwrap(), 4).unwrap();
    let hex_project::Created::Imported { clip, .. } = model
        .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
            name: "long".into(),
            path: "long.wav".into(),
            sample_rate: 48_000,
            frames: 480_000,
        }))
        .unwrap()
    else {
        panic!("import long clip");
    };
    let clip_ref = model.project().clip(clip).unwrap();
    let root = clip_ref.audio_event_root();
    let mut event = clip_ref.audio_events().events[0];
    // 20 ms curved fade-in (960 frames) on a 10 s (480_000 frame) event.
    let shape = hex_project::ClipFade::new(480_000, 0, 960, 0)
        .unwrap()
        .with_curve_laws([hex_project::ClipFade::DEFAULT_S_CURVE; 2]);
    let projected = hex_project::AudioEventFade::new(0, shape).unwrap();
    event.fade = Some(projected);
    let samples = fades::event_fade_samples(
        &root,
        event,
        projected,
        0..480_000,
        model.project().tempo_map(),
    );
    let ramp_interior: Vec<(f32, f32)> = samples
        .iter()
        .copied()
        .filter(|&(x, g)| x > 0.0 && x < 0.0025 && g > 0.01 && g < 0.99)
        .collect();
    assert!(
        ramp_interior.len() >= 16,
        "expected >= 16 adaptive interior samples inside 20 ms ramp, got {}",
        ramp_interior.len()
    );
    assert!(
        ramp_interior
            .windows(2)
            .all(|w| w[0].0 < w[1].0 && w[0].1 <= w[1].1),
        "adaptive ramp samples must be strictly ordered in x and monotonic in gain"
    );
}

#[gpui::test]
fn opt_drag_unlocks_event_bottom_fade_handle_vertically_without_trimming(cx: &mut TestAppContext) {
    let (_files, mut visual, editor, clip) = open(cx);
    focus_events(&mut visual);
    fade_key(&mut visual, true);
    let original_event = editor.read_with(&visual, |v, _| {
        v.state
            .as_ref()
            .unwrap()
            .project
            .clip(clip)
            .unwrap()
            .audio_events()
            .events[0]
    });
    let down = visual
        .debug_bounds("audio-event-fade-in-bottom-1")
        .expect("event bottom fade-in handle")
        .center();
    let opt = Modifiers {
        alt: true,
        ..Modifiers::default()
    };
    visual.simulate_mouse_down(down, MouseButton::Left, opt);
    let dragged = point(down.x + px(40.0), down.y - px(24.0));
    visual.simulate_mouse_move(dragged, MouseButton::Left, opt);
    visual.run_until_parked();
    let lifted_y = visual
        .debug_bounds("audio-event-fade-in-bottom-1")
        .expect("lifted event bottom fade-in handle")
        .center()
        .y;
    assert!(
        lifted_y < down.y - px(5.0),
        "opt-drag should lift event bottom fade handle vertically: before={:?}, after={:?}",
        down.y,
        lifted_y
    );
    // Release Opt slightly before mouse-up; event edge must remain untrimmed and floor committed.
    visual.simulate_mouse_up(dragged, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        let updated = v
            .state
            .as_ref()
            .unwrap()
            .project
            .clip(clip)
            .unwrap()
            .audio_events()
            .events[0];
        assert_eq!(
            (updated.start, updated.end),
            (original_event.start, original_event.end),
            "opt-drag vertical unlock must not trim event bounds"
        );
        let fade = updated.fade.expect("committed event floor fade").shape();
        assert!(fade.in_floor() > 0);
    });
}

#[gpui::test]
fn random_gain_changes_only_touched_events_and_redoes_the_same_draw(cx: &mut TestAppContext) {
    let (_files, mut visual, editor, clip) = open(cx);
    for at in [32_000, 64_000] {
        edit(&mut visual, &editor, clip, AudioEventEdit::Split { at });
    }
    let events = |view: &EditorView| {
        view.state
            .as_ref()
            .unwrap()
            .project
            .clip(clip)
            .unwrap()
            .audio_events()
    };
    let before = editor.update(&mut visual, |view, cx| {
        view.audio_detail.event.range = Some((16_000, 64_000));
        cx.notify();
        events(view)
    });
    visual.run_until_parked();
    for selector in ["audio-event-random-less", "audio-event-random-gain"] {
        let button = visual.debug_bounds(selector).unwrap();
        visual.simulate_click(button.center(), Modifiers::default());
        visual.run_until_parked();
    }
    pump(&editor, &mut visual);
    let after = editor.read_with(&visual, |view, _| {
        assert_eq!(view.audio_detail.random_gain_millidb, 2500);
        events(view)
    });
    assert_eq!(after.events.len(), 3);
    for event in &after.events[..2] {
        assert!((1..=2500).contains(&event.gain.millidb().abs()));
    }
    assert_eq!(after.events[2], before.events[2]);
    for (request, expected) in [(Request::Undo, before), (Request::Redo, after)] {
        editor.update(&mut visual, |view, _| assert!(view.enqueue(request)));
        pump(&editor, &mut visual);
        editor.read_with(&visual, |view, _| assert_eq!(events(view), expected));
    }
}

#[gpui::test]
fn g_falls_back_to_consolidation_only_inside_selected_warped_event_range(cx: &mut TestAppContext) {
    use hex_project::ClipCommand;
    cx.update(super::super::bind_editor_keys);
    let (_files, mut visual, editor, clip) = open(cx);
    let settings = editor.read_with(&visual, |v, _| {
        let p = &v.state.as_ref().unwrap().project;
        hex_project::default_audio_warp(
            p.clip(clip).unwrap(),
            p.tempo_map(),
            hex_project::WarpMode::RePitch,
        )
        .unwrap()
    });
    let beat = hex_project::BeatTime::ONE.raw();
    for command in [
        ClipCommand::SetAudioClipWarp {
            clip,
            settings: Some(settings),
        },
        ClipCommand::EditAudioEvents {
            clip,
            operation: AudioEventEdit::Delete {
                start: beat * 2,
                end: beat * 2 + beat / 2,
            },
        },
        ClipCommand::SetClipFades {
            clip,
            fade_in: 1200,
            fade_out: 1200,
        },
    ] {
        editor.update(&mut visual, |v, _| {
            assert!(v.enqueue(Request::Edit(Command::from(command))))
        });
        pump(&editor, &mut visual);
        editor.read_with(&visual, |v, _| assert!(v.error.is_none(), "{:?}", v.error));
    }
    let original = editor.read_with(&visual, |v, _| render_state(v));
    focus_events(&mut visual);
    let before = editor.update(&mut visual, |v, _| {
        v.audio_detail.event.range = Some((beat, 3 * beat));
        v.state.as_ref().unwrap().project.snapshot()
    });
    visual.simulate_keystrokes("g");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        assert!(v.error.is_none(), "{:?}", v.error);
        let project = &v.state.as_ref().unwrap().project;
        let mut pieces: Vec<_> = project.tracks()[0]
            .clips()
            .iter()
            .map(|c| (c.start(), c.duration()))
            .collect();
        pieces.sort();
        assert_eq!(pieces, [(0, 24_000), (24_000, 48_000), (72_000, 24_000)]);
        let result = project.clip(v.selected_clip.unwrap()).unwrap();
        assert_eq!(result.start(), 24_000);
        assert!(result.audio_edit().is_none());
        let rendered = render_state(v);
        assert!(original[..24_000] == rendered[..24_000]);
        assert!(original[72_000..] == rendered[72_000..]);
    });
    editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Undo)));
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        let mut restored = v.state.as_ref().unwrap().project.snapshot();
        restored.next_id = before.next_id;
        assert_eq!(restored, before);
    });
}

#[gpui::test]
fn separated_headers_move_and_nudge_together_without_moving_the_middle(cx: &mut TestAppContext) {
    let (_files, mut visual, editor, clip) = open(cx);
    for (start, end) in [(16_000, 32_000), (48_000, 64_000)] {
        edit(
            &mut visual,
            &editor,
            clip,
            AudioEventEdit::Delete { start, end },
        );
    }
    // Establish the free timeline before comparing retained source identities.
    edit(
        &mut visual,
        &editor,
        clip,
        AudioEventEdit::Place {
            event: 2,
            start: 32_001,
        },
    );
    let before = editor.update(&mut visual, |v, cx| {
        v.audio_detail.event.grid = SnapGrid::Off;
        cx.notify();
        v.state
            .as_ref()
            .unwrap()
            .project
            .clip(clip)
            .unwrap()
            .audio_events()
    });
    visual.run_until_parked();
    assert_eq!(before.events.len(), 3);
    let at = |id, visual: &mut VisualTestContext| {
        let b = visual
            .debug_bounds(match id {
                1 => "audio-event-1",
                2 => "audio-event-2",
                _ => "audio-event-3",
            })
            .unwrap();
        point(b.center().x, b.top() + px(8.))
    };
    let plain = Modifiers::default();
    let shift = Modifiers {
        shift: true,
        ..plain
    };
    let toggle = Modifiers {
        platform: true,
        control: true,
        ..plain
    };
    for (id, mods) in [(1, plain), (3, shift), (2, toggle)] {
        let p = at(id, &mut visual);
        visual.simulate_mouse_down(p, MouseButton::Left, mods);
        visual.simulate_mouse_up(p, MouseButton::Left, mods);
        visual.run_until_parked();
    }
    let down = at(1, &mut visual);
    let up = down + point(px(34.), px(0.));
    visual.simulate_mouse_down(down, MouseButton::Left, plain);
    visual.simulate_mouse_move(up, MouseButton::Left, plain);
    visual.simulate_mouse_up(up, MouseButton::Left, plain);
    pump(&editor, &mut visual);
    let current = |visual: &VisualTestContext| {
        editor.read_with(visual, |v, _| {
            v.state
                .as_ref()
                .unwrap()
                .project
                .clip(clip)
                .unwrap()
                .audio_events()
        })
    };
    let moved = current(&visual);
    let delta = moved.events[0].start;
    assert!(delta > 0);
    assert_eq!(moved.events[1], before.events[1]);
    assert_eq!(moved.events[2].start, before.events[2].start + delta);
    assert_eq!(moved.events[2].source_start, before.events[2].source_start);
    editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Undo)));
    pump(&editor, &mut visual);
    assert_eq!(current(&visual), before);
    editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Redo)));
    pump(&editor, &mut visual);
    assert_eq!(current(&visual), moved);
    visual.simulate_keystrokes("right");
    pump(&editor, &mut visual);
    let nudged = current(&visual);
    assert!(nudged.events[0].start > moved.events[0].start);
    assert_eq!(nudged.events[1], before.events[1]);
    assert_eq!(
        nudged.events[2].start - nudged.events[0].start,
        before.events[2].start
    );
}

#[gpui::test]
fn header_modifiers_and_y_keep_event_objects_distinct_from_time(cx: &mut TestAppContext) {
    let (_files, mut visual, editor, clip) = open(cx);
    for at in [24_000, 48_000, 72_000] {
        edit(&mut visual, &editor, clip, AudioEventEdit::Split { at });
    }
    let plain = Modifiers::default();
    let toggle = Modifiers {
        platform: true,
        control: true,
        ..plain
    };
    let click = |visual: &mut VisualTestContext, id, mods| {
        let b = visual.debug_bounds(id).unwrap();
        let p = point(b.center().x, b.top() + px(8.));
        visual.simulate_mouse_down(p, MouseButton::Left, mods);
        visual.simulate_mouse_up(p, MouseButton::Left, mods);
        visual.run_until_parked();
    };
    let check = |visual: &VisualTestContext, expected: &[u64], range| {
        editor.read_with(visual, |v, _| {
            let state = &v.audio_detail.event;
            let ids = (1..=4)
                .filter(|id| state.contains_event(*id))
                .collect::<Vec<_>>();
            assert_eq!(ids, expected);
            assert_eq!(state.range, range);
        });
    };
    click(&mut visual, "audio-event-1", plain);
    click(&mut visual, "audio-event-3", toggle);
    check(&visual, &[1, 3], None);
    click(
        &mut visual,
        "audio-event-4",
        Modifiers {
            shift: true,
            ..toggle
        },
    );
    check(&visual, &[1, 3, 4], None);
    click(&mut visual, "audio-event-4", toggle);
    check(&visual, &[1, 3], None);
    visual.simulate_keystrokes("y");
    check(&visual, &[], Some((0, 72_000)));
    visual.simulate_keystrokes("y");
    check(&visual, &[1, 2, 3], None);
    visual.simulate_keystrokes("escape");
    check(&visual, &[], None);
    click(&mut visual, "audio-event-4", plain);
    select(&mut visual, 0.1, 0.4);
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.audio_detail.event.selected, None);
        assert!(v.audio_detail.event.range.is_some_and(|(a, b)| a < b));
    });
}

#[gpui::test]
fn r_reverses_the_focused_event_objects_with_one_history_step_and_recall(cx: &mut TestAppContext) {
    let fixture = crate::editor::clip_drag_ui_test::tone_owned_fixture(cx);
    let (files, mut visual, editor, clip) = open_fixture(cx, fixture);
    for at in [24_000, 48_000] {
        edit(&mut visual, &editor, clip, AudioEventEdit::Split { at });
    }
    for (id, mods) in [
        ("audio-event-1", Modifiers::default()),
        (
            "audio-event-3",
            Modifiers {
                platform: true,
                control: true,
                ..Modifiers::default()
            },
        ),
    ] {
        let b = visual.debug_bounds(id).unwrap();
        let p = point(b.center().x, b.top() + px(8.));
        visual.simulate_mouse_down(p, MouseButton::Left, mods);
        visual.simulate_mouse_up(p, MouseButton::Left, mods);
        visual.run_until_parked();
    }
    let project = |visual: &VisualTestContext| {
        editor.read_with(visual, |v, _| v.state.as_ref().unwrap().project.clone())
    };
    let before = project(&visual);
    let mut expected = editor.read_with(&visual, |v, _| render_accepted_event(v, clip));
    expected[..24_000].reverse();
    expected[48_000..].reverse();
    assert_ne!(expected[0], expected[24_000]);
    editor.read_with(&visual, |view, _| {
        let operation = AudioEventEdit::Reverse { events: vec![1, 3] };
        let preview = view.placement_preview(&operation).unwrap();
        let events = preview.clip().audio_events();
        let first = preview
            .transformed_waveform(events.events[0])
            .expect("reversed waveform while the edit is pending");
        assert!(first.waveform.peaks_for_frames(0, 1).unwrap()[0].min < 0.);
        assert!(first.waveform.peaks_for_frames(23_999, 24_000).unwrap()[0].max > 0.);
        assert!(preview.transformed_waveform(events.events[1]).is_none());
        assert_eq!(
            preview
                .transformed_waveform(events.events[2])
                .unwrap()
                .frame_start,
            48_000
        );
    });
    visual.simulate_modifiers_change(Modifiers::default());
    visual.simulate_keystrokes("r");
    pump(&editor, &mut visual);
    let reversed = project(&visual);
    let actual = editor.read_with(&visual, |v, _| render_accepted_event(v, clip));
    assert_eq!(actual.len(), expected.len());
    assert_eq!(
        actual.iter().zip(&expected).position(|(a, b)| a != b),
        None,
        "first mismatched output frame"
    );
    let changed = reversed.clip(clip).unwrap();
    let events = changed.audio_events();
    assert!(changed.audio_event_root().content_view.is_none());
    assert_eq!(changed.duration(), before.clip(clip).unwrap().duration());
    for e in &events.events {
        let source = events
            .retained_source(e.source)
            .expect("each selected read has a private direction");
        assert_eq!(
            source
                .clip
                .audio_event_root()
                .content_view
                .is_some_and(|view| view.window.reversed),
            e.id != 2
        );
    }
    assert!(visual.debug_bounds("audio-event-waveform-1").is_some());
    editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Undo)));
    pump(&editor, &mut visual);
    assert_eq!(project(&visual), before);
    editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Redo)));
    pump(&editor, &mut visual);
    assert_eq!(project(&visual), reversed);
    let path = files.root().join("event-reversal.hex");
    for request in [Request::SaveNew(path.clone()), Request::Open(path)] {
        editor.update(&mut visual, |v, _| assert!(v.enqueue(request)));
        pump(&editor, &mut visual);
    }
    assert_eq!(project(&visual).clip(clip).unwrap().audio_events(), events);
}

#[gpui::test]
fn separated_events_copy_cut_paste_and_duplicate_only_occupied_spans(cx: &mut TestAppContext) {
    let (_files, mut visual, editor, clip) = open(cx);
    for at in [8_000, 16_000, 24_000, 32_000, 40_000, 48_000] {
        edit(&mut visual, &editor, clip, AudioEventEdit::Split { at });
    }
    let current = |v: &VisualTestContext| {
        editor.read_with(v, |view, _| {
            view.state
                .as_ref()
                .unwrap()
                .project
                .clip(clip)
                .unwrap()
                .audio_events()
        })
    };
    let original = current(&visual);
    let select_separated = |visual: &mut VisualTestContext| {
        for (label, toggle) in [("audio-event-1", false), ("audio-event-3", true)] {
            let b = visual.debug_bounds(label).unwrap();
            let at = point(b.center().x, b.top() + px(8.));
            let mods = Modifiers {
                platform: toggle,
                control: toggle,
                ..Modifiers::default()
            };
            visual.simulate_mouse_down(at, MouseButton::Left, mods);
            visual.simulate_mouse_up(at, MouseButton::Left, mods);
            visual.run_until_parked();
        }
        visual.simulate_modifiers_change(Modifiers::default());
    };
    select_separated(&mut visual);
    visual.simulate_keystrokes("cmd-x");
    pump(&editor, &mut visual);
    let cut = current(&visual);
    assert_eq!(
        cut.events.iter().map(|e| e.id).collect::<Vec<_>>(),
        [2, 4, 5, 6, 7]
    );
    editor.update(&mut visual, |v, _| v.audio_detail.event.cursor = 24_000);
    visual.simulate_keystrokes("cmd-v");
    pump(&editor, &mut visual);
    let pasted = current(&visual);
    assert_eq!(pasted.events[2], original.events[4]);
    assert_eq!(
        (pasted.events[1].source_start, pasted.events[3].source_start),
        (0, 16_000)
    );
    for _ in 0..2 {
        editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Undo)));
        pump(&editor, &mut visual);
    }
    assert_eq!(current(&visual), original);
    select_separated(&mut visual);
    visual.simulate_keystrokes("d");
    pump(&editor, &mut visual);
    let copied = current(&visual);
    assert_eq!(
        (copied.events[3].source_start, copied.events[5].source_start),
        (0, 16_000)
    );
    assert_eq!(copied.events[4].id, original.events[4].id);
    editor.read_with(&visual, |v, _| {
        let s = &v.audio_detail.event;
        assert!(s.contains_event(copied.events[3].id) && s.contains_event(copied.events[5].id));
        assert_eq!(s.selected_ids().count(), 2);
    });
    visual.simulate_keystrokes("cmd-d");
    pump(&editor, &mut visual);
    let again = current(&visual);
    assert_eq!(
        (again.events[6].source_start, again.events[8].source_start),
        (0, 16_000)
    );
    visual.simulate_keystrokes("backspace");
    pump(&editor, &mut visual);
    let deleted = current(&visual);
    assert_eq!(&deleted.events[6..], &[again.events[7], again.events[9]]);
}

#[gpui::test]
fn command_y_restarts_at_each_event_and_shortens_the_last_read(cx: &mut TestAppContext) {
    let (_files, mut visual, editor, clip) = open(cx);
    for at in [10_000, 35_000, 56_000, 80_000] {
        edit(&mut visual, &editor, clip, AudioEventEdit::Split { at });
    }
    focus_events(&mut visual);
    editor.update(&mut visual, |v, _| {
        let s = &mut v.audio_detail.event;
        s.range = None;
        s.select_only(Some(1));
    });
    visual.simulate_keystrokes("cmd-c");
    editor.update(&mut visual, |v, _| {
        let events = v
            .state
            .as_ref()
            .unwrap()
            .project
            .clip(clip)
            .unwrap()
            .audio_events();
        let s = &mut v.audio_detail.event;
        s.select_only(Some(2));
        s.select_header(
            4,
            &events.events,
            Modifiers {
                platform: true,
                control: true,
                ..Modifiers::default()
            },
        );
    });
    visual.simulate_keystrokes("cmd-y");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        let events = v
            .state
            .as_ref()
            .unwrap()
            .project
            .clip(clip)
            .unwrap()
            .audio_events();
        let reads: Vec<_> = events
            .events
            .iter()
            .map(|e| (e.start, e.end, e.source_start))
            .collect();
        assert_eq!(
            reads,
            [
                (0, 10_000, 0),
                (10_000, 20_000, 0),
                (20_000, 30_000, 0),
                (30_000, 35_000, 0),
                (35_000, 56_000, 35_000),
                (56_000, 66_000, 0),
                (66_000, 76_000, 0),
                (76_000, 80_000, 0),
                (80_000, 96_000, 80_000)
            ]
        );
    });
}

#[gpui::test]
fn shift_d_loops_separated_events_by_their_own_periods_and_refuses_a_collision(
    cx: &mut TestAppContext,
) {
    let (_files, mut visual, editor, clip) = open(cx);
    for at in [12_000, 48_000, 56_000] {
        edit(&mut visual, &editor, clip, AudioEventEdit::Split { at });
    }
    focus_events(&mut visual);
    editor.update(&mut visual, |v, _| {
        v.audio_detail.event.select_events([1, 3])
    });
    let current = |v: &VisualTestContext| {
        editor.read_with(v, |view, _| {
            let clip = view.state.as_ref().unwrap().project.clip(clip).unwrap();
            assert_eq!(clip.duration(), 96_000);
            clip.audio_events()
        })
    };
    let initial = current(&visual);
    for step in 1..=3 {
        visual.simulate_keystrokes("shift-d");
        pump(&editor, &mut visual);
        let events = current(&visual);
        let lengths: Vec<_> = events
            .events
            .iter()
            .filter(|e| e.id == 1 || e.id == 3)
            .map(|e| (e.start, e.length()))
            .collect();
        assert_eq!(
            lengths,
            [(0, 12_000 * (step + 1)), (48_000, 8_000 * (step + 1))]
        );
        editor.read_with(&visual, |v, _| {
            assert!(v.audio_detail.event.contains_event(1));
            assert!(v.audio_detail.event.contains_event(3));
        });
        if step == 1 {
            visual.simulate_keystrokes("cmd-z");
            pump(&editor, &mut visual);
            assert_eq!(current(&visual), initial);
            visual.simulate_keystrokes("cmd-shift-z");
            pump(&editor, &mut visual);
            assert_eq!(current(&visual), events);
            editor.update(&mut visual, |v, _| {
                v.audio_detail.event.select_events([1, 3])
            });
        }
    }
    let before = current(&visual);
    visual.simulate_keystrokes("shift-d");
    visual.run_until_parked();
    assert_eq!(current(&visual), before);
    editor.read_with(&visual, |v, _| {
        assert!(v.audio_detail.event.pending.is_none());
        assert!(v.error.is_some());
    });
}

#[gpui::test]
fn shift_d_loops_only_the_explicit_time_and_preserves_its_gap(cx: &mut TestAppContext) {
    let (_files, mut visual, editor, clip) = open(cx);
    edit(
        &mut visual,
        &editor,
        clip,
        AudioEventEdit::Delete {
            start: 12_000,
            end: 24_000,
        },
    );
    focus_events(&mut visual);
    editor.update(&mut visual, |v, _| {
        v.audio_detail.event.range = Some((6_000, 30_000))
    });
    visual.simulate_keystrokes("shift-d");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        let clip = v.state.as_ref().unwrap().project.clip(clip).unwrap();
        assert_eq!(clip.duration(), 96_000);
        let events = clip.audio_events();
        let grouped = events
            .events
            .iter()
            .find(|e| e.start == 6_000 && e.end == 54_000)
            .expect("loop covering the two cycles");
        assert_eq!(v.audio_detail.event.selected, Some(grouped.id));
        assert!(
            events
                .retained_source(grouped.source)
                .unwrap()
                .clip
                .repeats()
        );
    });
}

#[gpui::test]
fn releasing_slip_modifiers_below_the_header_cannot_move_or_copy_the_event(
    cx: &mut TestAppContext,
) {
    let (_files, mut visual, editor, clip) = open(cx);
    for at in [24_000, 48_000] {
        edit(&mut visual, &editor, clip, AudioEventEdit::Split { at });
    }
    editor.update(&mut visual, |view, _| {
        view.audio_detail.event.grid = SnapGrid::Off
    });
    let slip = Modifiers {
        platform: true,
        control: true,
        alt: true,
        ..Modifiers::default()
    };
    let title = visual.debug_bounds("audio-event-2-active").unwrap();
    let down = point(title.center().x, title.bottom());
    let up = point(down.x + title.size.width * 0.4, down.y);
    let current = |visual: &VisualTestContext| {
        editor.read_with(visual, |v, _| {
            v.state
                .as_ref()
                .unwrap()
                .project
                .clip(clip)
                .unwrap()
                .clone()
        })
    };
    let original = current(&visual);
    for remaining in [
        Modifiers {
            alt: true,
            ..Modifiers::default()
        },
        Modifiers { alt: false, ..slip },
        Modifiers::default(),
    ] {
        visual.simulate_mouse_down(down, MouseButton::Left, slip);
        visual.simulate_mouse_move(up, MouseButton::Left, slip);
        visual.run_until_parked();
        let preview = editor.read_with(&visual, |v, _| {
            let gesture = v.audio_detail.event.gesture.as_ref().unwrap();
            gesture
                .placement
                .as_ref()
                .expect("slipped source")
                .clip()
                .clone()
        });
        assert_ne!(preview, original);
        let events = preview.audio_events();
        assert_eq!(events.events.len(), 3);
        assert_eq!(
            (events.events[1].start, events.events[1].end),
            (24_000, 48_000)
        );
        visual.simulate_modifiers_change(remaining);
        visual.simulate_mouse_up(up, MouseButton::Left, remaining);
        visual.simulate_modifiers_change(Modifiers::default());
        pump(&editor, &mut visual);
        assert_eq!(current(&visual), preview, "released with {remaining:?}");
        visual.simulate_keystrokes("cmd-z");
        pump(&editor, &mut visual);
        assert_eq!(current(&visual), original);
    }
}

#[gpui::test]
fn content_slide_keeps_stretched_event_waveform(cx: &mut TestAppContext) {
    let (_files, mut visual, editor, clip) = open(cx);
    for at in [24_000, 48_000] {
        edit(&mut visual, &editor, clip, AudioEventEdit::Split { at });
    }
    edit(
        &mut visual,
        &editor,
        clip,
        AudioEventEdit::Transform(AudioEventTransform::Stretch {
            event: 2,
            start: 24_000,
            end: 54_000,
        }),
    );
    let cache = editor.update(&mut visual, |v, _| {
        v.audio_detail.event.grid = SnapGrid::Off;
        std::rc::Rc::clone(&v.audio_detail.waveform_geometry_cache)
    });
    editor.read_with(&visual, |v, _| {
        for ticks in [-3_000, 3_000] {
            let operation = AudioEventEdit::Transform(AudioEventTransform::Slide {
                events: vec![2],
                ticks,
            });
            let preview = v.placement_preview(&operation).unwrap();
            let events = preview.clip().audio_events();
            let event = events.events.iter().find(|e| e.id == 2).unwrap();
            let wave = &preview.transformed_waveform(*event).unwrap().waveform;
            let audible = |frame| wave.peaks_for_frames(frame, frame + 1).unwrap()[0].max > 0.;
            assert_eq!(audible(1_500), ticks > 0);
            assert!(audible(15_000));
            assert_eq!(audible(28_500), ticks < 0);
        }
    });
    let b = visual
        .debug_bounds("audio-event-waveform-2")
        .expect("accepted event");
    let down = b.center();
    let up = point(down.x + b.size.width * 0.125, down.y);
    let mods = Modifiers {
        alt: true,
        platform: true,
        control: true,
        ..Default::default()
    };
    visual.simulate_mouse_down(down, MouseButton::Left, mods);
    for release in [false, true] {
        cache.borrow_mut().clear_paint_samples();
        if release {
            visual.simulate_mouse_up(up, MouseButton::Left, mods);
        } else {
            visual.simulate_mouse_move(up, MouseButton::Left, mods);
        }
        visual.run_until_parked();
        assert_eq!(visual.debug_bounds("audio-event-waveform-2"), Some(b));
        assert!(
            cache
                .borrow()
                .painted_waveforms()
                .iter()
                .any(|paint| paint.bounds == b && paint.ordinates[0].1 - paint.ordinates[0].0 > 1.),
            "missing event waveform, released={release}"
        );
    }
    pump(&editor, &mut visual);
    assert_eq!(visual.debug_bounds("audio-event-waveform-2"), Some(b));
}

#[gpui::test]
fn content_slide_keeps_pitched_event_source_beyond_split(cx: &mut TestAppContext) {
    let (_files, mut visual, editor, clip) = open(cx);
    editor.update(&mut visual, |v, _| {
        assert!(v.enqueue(Request::Edit(
            hex_project::ClipCommand::SetAudioClipPitch { clip, cents: 137 }.into()
        )));
    });
    pump(&editor, &mut visual);
    edit(
        &mut visual,
        &editor,
        clip,
        AudioEventEdit::Split { at: 48_000 },
    );
    editor.read_with(&visual, |v, _| {
        let operation = AudioEventEdit::Transform(AudioEventTransform::Slide {
            events: vec![1],
            ticks: 12_000,
        });
        let preview = v.placement_preview(&operation).unwrap();
        let events = preview.clip().audio_events();
        let wave = &preview
            .transformed_waveform(events.events[0])
            .unwrap()
            .waveform;
        assert!(wave.peaks_for_frames(42_000, 42_001).unwrap()[0].max > 0.);
        assert!(preview.transformed_waveform(events.events[1]).is_none());
    });
    edit(
        &mut visual,
        &editor,
        clip,
        AudioEventEdit::Transform(AudioEventTransform::Loop {
            event: 1,
            start: 0,
            end: 72_000,
        }),
    );
    editor.read_with(&visual, |v, _| {
        let operation = AudioEventEdit::Transform(AudioEventTransform::Slide {
            events: vec![1],
            ticks: 84_000,
        });
        let preview = v.placement_preview(&operation).unwrap();
        let events = preview.clip().audio_events();
        let event = events.events[0];
        assert!(events.retained_source(event.source).unwrap().clip.repeats());
        let wave = &preview.transformed_waveform(event).unwrap().waveform;
        assert!(
            wave.peaks_for_frames(42_000, 42_001).unwrap()[0].max > 0.,
            "the slide should wrap over processed audio"
        );
    });
}

#[gpui::test]
fn modified_event_gestures_hold_cancel_and_commit_the_same_read(cx: &mut TestAppContext) {
    let (_files, mut visual, editor, clip) = open(cx);
    for at in [24_000, 48_000] {
        edit(&mut visual, &editor, clip, AudioEventEdit::Split { at });
    }
    editor.update(&mut visual, |v, _| {
        v.audio_detail.event.grid = SnapGrid::Off
    });
    let b = visual.debug_bounds("audio-events-waveform").unwrap();
    let before = editor.read_with(&visual, |v, _| v.state.as_ref().unwrap().project.clone());
    for (mode, mods) in [
        (
            "cancel",
            Modifiers {
                alt: true,
                ..Modifiers::default()
            },
        ),
        (
            "loop",
            Modifiers {
                alt: true,
                ..Modifiers::default()
            },
        ),
        (
            "stretch",
            Modifiers {
                shift: true,
                ..Modifiers::default()
            },
        ),
        (
            "slip",
            Modifiers {
                alt: true,
                platform: true,
                control: true,
                ..Modifiers::default()
            },
        ),
    ] {
        let down = if mode == "slip" {
            point(b.left() + b.size.width * 0.375, b.bottom() - px(12.))
        } else {
            point(b.left() + b.size.width * 0.5 - px(1.), b.top() + px(26.))
        };
        let up = point(down.x + b.size.width * 0.125, down.y);
        visual.simulate_mouse_down(down, MouseButton::Left, mods);
        visual.simulate_mouse_move(up, MouseButton::Left, mods);
        visual.run_until_parked();
        let held = editor.read_with(&visual, |v, _| {
            let g = v.audio_detail.event.gesture.as_ref().unwrap();
            let candidate = g
                .placement
                .as_ref()
                .unwrap_or_else(|| {
                    panic!(
                        "missing {mode} preview, error {:?}, operation {:?}",
                        v.error, g.operation
                    )
                })
                .clip();
            let events = candidate.audio_events();
            let event = events.events.iter().find(|e| e.id == 2).unwrap();
            assert_eq!(event.start, 24_000);
            if mode == "slip" {
                assert_eq!(event.end, 48_000);
                assert_ne!(candidate, before.clip(clip).unwrap());
            } else {
                assert!(event.end > 59_000 && event.end < 61_000);
                let read = &events.retained_source(event.source).unwrap().clip;
                if mode == "stretch" {
                    assert!(read.audio_event_root().domain.warp_enabled);
                } else {
                    assert!(read.repeats());
                }
            }
            candidate.clone()
        });
        let wave = visual
            .debug_bounds("audio-event-waveform-2")
            .unwrap_or_else(|| panic!("missing waveform for {mode}"));
        if mode == "cancel" {
            visual.simulate_keystrokes("escape");
        }
        visual.simulate_mouse_up(up, MouseButton::Left, mods);
        visual.simulate_modifiers_change(Modifiers::default());
        if mode != "cancel" {
            assert_eq!(visual.debug_bounds("audio-event-waveform-2"), Some(wave));
            pump(&editor, &mut visual);
            assert_eq!(visual.debug_bounds("audio-event-waveform-2"), Some(wave));
            editor.read_with(&visual, |v, _| {
                assert_eq!(v.state.as_ref().unwrap().project.clip(clip), Some(&held))
            });
            visual.simulate_keystrokes("cmd-z");
            pump(&editor, &mut visual);
        }
        editor.read_with(&visual, |v, _| {
            assert_eq!(v.state.as_ref().unwrap().project, before)
        });
    }
}

#[gpui::test]
fn audio_inspector_tracks_event_group_and_time_at_compact_width(cx: &mut TestAppContext) {
    let (_files, mut visual, editor, clip) = open(cx);
    visual.simulate_resize(size(px(1060.), px(760.)));
    for at in [32_000, 64_000] {
        edit(&mut visual, &editor, clip, AudioEventEdit::Split { at });
    }
    let events = |view: &EditorView| {
        view.state
            .as_ref()
            .unwrap()
            .project
            .clip(clip)
            .unwrap()
            .audio_events()
    };
    let before = editor.read_with(&visual, |view, _| events(view));
    let ids = [before.events[0].id, before.events[2].id];
    let grid = visual.debug_bounds("audio-event-grid").unwrap();
    let inspector = visual.debug_bounds("arrangement-audio-controls").unwrap();
    for (count, label) in [
        (1, "audio-inspector-event"),
        (0, "audio-inspector-time"),
        (2, "audio-inspector-events"),
    ] {
        editor.update(&mut visual, |view, cx| {
            let state = &mut view.audio_detail.event;
            state.select_events(ids[..count].iter().copied());
            if count == 0 {
                state.range = Some((16_000, 48_000));
            }
            cx.notify();
        });
        visual.run_until_parked();
        for name in ["audio-event-random-gain", "audio-event-random-more", label] {
            let bounds = visual.debug_bounds(name).expect(name);
            assert!(
                inspector.contains(&bounds.center()),
                "{name} must be accessible in the inspector"
            );
        }
        assert_eq!(visual.debug_bounds("audio-event-grid"), Some(grid));
        editor.read_with(&visual, |view, _| {
            assert_eq!(view.processing_event(clip).is_some(), count == 1);
        });
    }
    let target = visual.debug_bounds("audio-event-random-gain").unwrap();
    visual.simulate_click(target.center(), Modifiers::default());
    visual.run_until_parked();
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        let after = events(view);
        assert_ne!(after.events[0].gain, before.events[0].gain);
        assert_ne!(after.events[2].gain, before.events[2].gain);
        assert_eq!(after.events[1], before.events[1]);
    });
}

#[gpui::test]
fn separated_event_levels_move_together_and_fades_skip_authored_edges(cx: &mut TestAppContext) {
    let (files, mut visual, editor, clip) = open(cx);
    for at in [24_000, 48_000, 72_000] {
        edit(&mut visual, &editor, clip, AudioEventEdit::Split { at });
    }
    let project = |v: &EditorView| v.state.as_ref().unwrap().project.clone();
    let events = |v: &EditorView| project(v).clip(clip).unwrap().audio_events();
    let ids = editor.read_with(&visual, |v, _| {
        events(v).events.iter().map(|e| e.id).collect::<Vec<_>>()
    });
    edit(
        &mut visual,
        &editor,
        clip,
        AudioEventEdit::SetGain {
            event: ids[2],
            gain: hex_project::ClipGain::new(-3000).unwrap(),
        },
    );
    let existing = editor.read_with(&visual, |v, _| {
        let p = project(v);
        p.clip(clip)
            .unwrap()
            .default_event_fade(ids[3], 8, p.tempo_map())
            .unwrap()
            .unwrap()
    });
    edit(
        &mut visual,
        &editor,
        clip,
        AudioEventEdit::SetFade {
            event: ids[3],
            fade: Some(existing),
        },
    );
    focus_events(&mut visual);
    editor.update(&mut visual, |v, cx| {
        v.settings.track_defaults.set_test_split_fade(false, 12);
        v.audio_detail.event.select_events([ids[0], ids[2], ids[3]]);
        cx.notify();
    });
    visual.run_until_parked();
    let before = editor.read_with(&visual, |v, _| project(v));
    let down = visual.debug_bounds("audio-event-gain-1").unwrap().center();
    let up = point(down.x, down.y + px(20.));
    let opt = Modifiers {
        alt: true,
        ..Modifiers::default()
    };
    for cancel in [true, false] {
        visual.simulate_mouse_down(down, MouseButton::Left, opt);
        visual.simulate_mouse_move(up, MouseButton::Left, opt);
        editor.read_with(&visual, |v, _| {
            assert_eq!(v.held_event_gain_delta(), Some(-2000));
            let op = v
                .audio_detail
                .event
                .gesture
                .as_ref()
                .unwrap()
                .operation
                .as_ref()
                .unwrap();
            assert!(matches!(op, AudioEventEdit::SetGains { gains } if gains.len() == 3));
        });
        assert!(visual.debug_bounds("audio-event-gain-value-1").is_some());
        assert!(visual.debug_bounds("audio-event-gain-value-3").is_some());
        assert!(visual.debug_bounds("audio-event-gain-value-2").is_none());
        if cancel {
            editor.update(&mut visual, |view, _| {
                view.event_update_gain(f32::from(down.x), f32::from(down.y) + 900., false);
                assert_eq!(
                    view.held_event_gain_delta(),
                    Some(hex_project::ClipGain::MIN_MILLIDB + 3000)
                );
            });
            visual.simulate_keystrokes("escape");
        }
        visual.simulate_mouse_up(up, MouseButton::Left, opt);
        pump(&editor, &mut visual);
        if cancel {
            editor.read_with(&visual, |v, _| assert_eq!(project(v), before));
        }
    }
    let gained = editor.read_with(&visual, |v, _| {
        let e = events(v);
        assert_eq!(
            e.events
                .iter()
                .map(|x| x.gain.millidb())
                .collect::<Vec<_>>(),
            [-2000, 0, -5000, -2000]
        );
        assert_eq!(
            e.events[1],
            before.clip(clip).unwrap().audio_events().events[1]
        );
        project(v)
    });
    visual.simulate_keystrokes("alt-f");
    pump(&editor, &mut visual);
    let faded = editor.read_with(&visual, |v, _| {
        let e = events(v);
        for i in [0, 2] {
            let fade = e.events[i].fade.expect("selected event fades").shape();
            assert_eq!((fade.fade_in(), fade.fade_out()), (576, 576));
            assert_eq!(
                fade.curve_laws(),
                [hex_project::ClipFade::DEFAULT_S_CURVE; 2]
            );
        }
        assert_eq!(e.events[3].fade, Some(existing));
        assert_eq!(
            e.events[1],
            before.clip(clip).unwrap().audio_events().events[1]
        );
        project(v)
    });
    for (request, expected) in [
        (Request::Undo, &gained),
        (Request::Undo, &before),
        (Request::Redo, &gained),
        (Request::Redo, &faded),
    ] {
        editor.update(&mut visual, |v, _| assert!(v.enqueue(request)));
        pump(&editor, &mut visual);
        editor.read_with(&visual, |v, _| assert_eq!(&project(v), expected));
    }
    assert_eq!(
        *crate::editor::midi_ruler::roundtrip(&editor, &mut visual, &files),
        *faded
    );
}

#[gpui::test]
fn event_menu_groups_selected_headers_across_silence_and_preserves_a_time_edit(
    cx: &mut TestAppContext,
) {
    let (_files, mut visual, editor, clip) = open(cx);
    edit(
        &mut visual,
        &editor,
        clip,
        AudioEventEdit::Delete {
            start: 24_000,
            end: 48_000,
        },
    );
    focus_events(&mut visual);
    editor.update(&mut visual, |view, _| {
        let events = view
            .state
            .as_ref()
            .unwrap()
            .project
            .clip(clip)
            .unwrap()
            .audio_events();
        view.audio_detail
            .event
            .select_events(events.events.iter().map(|event| event.id));
    });
    let body = visual.debug_bounds("audio-events-waveform").unwrap();
    let at = point(body.left() + body.size.width * 0.125, body.top() + px(42.0));
    let menu_action = |visual: &mut VisualTestContext, label: &str| {
        visual.simulate_mouse_down(at, MouseButton::Right, Modifiers::default());
        visual.simulate_mouse_up(at, MouseButton::Right, Modifiers::default());
        let index = editor.read_with(visual, |v, _| {
            let items = &v.interaction.context_menu.as_ref().unwrap().items;
            items
                .iter()
                .position(|item| item.label == label)
                .expect("event command")
        });
        visual.simulate_keystrokes(&format!("{}enter", "down ".repeat(index)));
        pump(&editor, visual);
    };
    menu_action(&mut visual, "group");
    editor.read_with(&visual, |view, _| {
        let parent = view.state.as_ref().unwrap().project.clip(clip).unwrap();
        let events = parent.audio_events();
        assert_eq!(events.events.len(), 1, "{:?}", view.error);
        let grouped = &events.events[0];
        assert_eq!(
            (parent.duration(), grouped.start, grouped.end),
            (96_000, 0, 96_000)
        );
        assert_eq!(view.audio_detail.event.selected, Some(grouped.id));
        let inner = events
            .retained_source(grouped.source)
            .unwrap()
            .clip
            .audio_events();
        assert_eq!(
            inner
                .events
                .iter()
                .map(|e| (e.start, e.end))
                .collect::<Vec<_>>(),
            [(0, 24_000), (48_000, 96_000)]
        );
    });
    editor.update(&mut visual, |v, _| {
        v.audio_detail.event.range = Some((6_000, 18_000))
    });
    menu_action(&mut visual, "toggle active");
    editor.read_with(&visual, |v, _| {
        let events = v
            .state
            .as_ref()
            .unwrap()
            .project
            .clip(clip)
            .unwrap()
            .audio_events();
        assert_eq!(
            events
                .events
                .iter()
                .map(|e| (e.start, e.end, e.active))
                .collect::<Vec<_>>(),
            [(0, 6000, true), (6000, 18000, false), (18000, 96000, true)],
            "{:?}",
            v.error
        );
    });
}

#[gpui::test]
fn grouping_headers_leaves_intervening_unselected_events_alone(cx: &mut TestAppContext) {
    let (_files, mut visual, editor, clip) = open(cx);
    for at in [24_000, 48_000] {
        edit(&mut visual, &editor, clip, AudioEventEdit::Split { at });
    }
    focus_events(&mut visual);
    editor.update(&mut visual, |v, _| {
        v.audio_detail.event.select_events([1, 3])
    });
    visual.simulate_keystrokes("g");
    visual.run_until_parked();
    editor.read_with(&visual, |v, _| {
        assert!(!v.edit_pending());
        assert!(v.audio_detail.event.pending.is_none());
        let events = v
            .state
            .as_ref()
            .unwrap()
            .project
            .clip(clip)
            .unwrap()
            .audio_events();
        assert_eq!(events.events.len(), 3);
        assert!(v.error.as_ref().is_some_and(|e| e.contains("unselected")));
    });
}

#[gpui::test]
fn event_menu_cannot_delete_a_later_selection(cx: &mut TestAppContext) {
    let (_files, mut visual, editor, clip) = open(cx);
    edit(
        &mut visual,
        &editor,
        clip,
        AudioEventEdit::Split { at: 24000 },
    );
    focus_events(&mut visual);
    visual.update(|window, cx| {
        editor.update(cx, |v, cx| {
            v.audio_detail.event.select_only(Some(1));
            let (_, action) = v
                .event_menu_actions()
                .into_iter()
                .find(|(label, _)| *label == "delete")
                .unwrap();
            assert!(action.current(v));
            v.advance_audio_event_selection_intent();
            v.audio_detail.event.select_only(Some(2));
            assert!(!action.current(v));
            action.run(v, window, cx);
            assert!(v.audio_detail.event.pending.is_none());
            assert!(!v.edit_pending());
        });
    });
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        assert_eq!(
            v.state
                .as_ref()
                .unwrap()
                .project
                .clip(clip)
                .unwrap()
                .audio_events()
                .events
                .len(),
            2
        )
    });
}

#[gpui::test]
fn normalize_separated_events_creates_independent_files_and_reopens_as_one_edit(
    cx: &mut TestAppContext,
) {
    let (files, mut visual, editor, clip) = open(cx);
    std::fs::write(files.root().join(".hex-project"), []).unwrap();
    let run = |visual: &mut VisualTestContext, request| {
        editor.update(&mut *visual, |v, _| assert!(v.enqueue(request)));
        pump(&editor, visual);
    };
    run(
        &mut visual,
        Request::SaveNew(files.root().join("before.hex")),
    );
    for at in [24000, 48000] {
        edit(&mut visual, &editor, clip, AudioEventEdit::Split { at });
    }
    focus_events(&mut visual);
    editor.update(&mut visual, |v, _| {
        v.audio_detail.event.select_events([1, 3])
    });
    let body = visual.debug_bounds("audio-events-waveform").unwrap();
    let at = point(body.left() + body.size.width * 0.125, body.top() + px(42.0));
    visual.simulate_mouse_down(at, MouseButton::Right, Modifiers::default());
    visual.simulate_mouse_up(at, MouseButton::Right, Modifiers::default());
    visual.simulate_keystrokes("enter");
    pump(&editor, &mut visual);
    let verify = |visual: &VisualTestContext| {
        editor.read_with(visual, |v, _| {
            let p = &v.state.as_ref().unwrap().project;
            let parent = p.clip(clip).unwrap();
            let events = parent.audio_events();
            let asset = |index: usize| {
                events
                    .retained_source(events.events[index].source)
                    .unwrap()
                    .clip
                    .asset()
            };
            assert_ne!(asset(0), parent.asset());
            assert_eq!(asset(1), parent.asset());
            assert_ne!(asset(2), parent.asset());
            assert_ne!(asset(2), asset(0));
            for (i, len) in [(0, 24000), (2, 48000)] {
                let item = p.asset(asset(i)).unwrap();
                assert!(item.path().is_file());
                assert_eq!(item.playback_frames(), len);
            }
            assert_eq!(
                events
                    .events
                    .iter()
                    .map(|e| (e.start, e.end, e.gain.millidb()))
                    .collect::<Vec<_>>(),
                [(0, 24000, 0), (24000, 48000, 0), (48000, 96000, 0)]
            );
        })
    };
    verify(&visual);
    run(&mut visual, Request::Undo);
    editor.read_with(&visual, |v, _| {
        assert!(
            v.state
                .as_ref()
                .unwrap()
                .project
                .clip(clip)
                .unwrap()
                .audio_events()
                .sources
                .is_empty()
        )
    });
    run(&mut visual, Request::Redo);
    verify(&visual);
    let path = files.root().join("after.hex");
    run(&mut visual, Request::SaveNew(path.clone()));
    run(&mut visual, Request::Open(path));
    verify(&visual);
}

#[gpui::test]
fn console_sample_uses_shared_event_selection_deletion_and_history(cx: &mut TestAppContext) {
    console_events(cx, false, false);
}

#[gpui::test]
fn cycling_console_sample_keeps_its_loop_through_event_edit_and_history(cx: &mut TestAppContext) {
    console_events(cx, true, false);
}

#[gpui::test]
fn warped_console_clip_keeps_its_events_gain_and_fades_when_dragged_back(cx: &mut TestAppContext) {
    console_events(cx, false, true);
}

fn console_events(cx: &mut TestAppContext, cycling: bool, warped: bool) {
    use hex_project::ClipCommand;
    let (_files, mut visual, editor, source) = open(cx);
    if warped {
        let warp = editor.read_with(&visual, |v, _| {
            let p = &v.state.as_ref().unwrap().project;
            hex_project::default_audio_warp(
                p.clip(source).unwrap(),
                p.tempo_map(),
                hex_project::WarpMode::RePitch,
            )
            .unwrap()
        });
        for command in [
            ClipCommand::SetAudioClipWarp {
                clip: source,
                settings: Some(warp),
            },
            ClipCommand::SetAudioClipGain {
                clip: source,
                millidb: -6000,
            },
            ClipCommand::SetClipFades {
                clip: source,
                fade_in: 960,
                fade_out: 1920,
            },
        ] {
            editor.update(&mut visual, |v, _| {
                assert!(v.enqueue(Request::Edit(command.into())))
            });
            pump(&editor, &mut visual);
        }
    }
    editor.update(&mut visual, |v, _| {
        assert!(v.enqueue(Request::Edit(
            ClipCommand::AddScene { name: "row".into() }.into()
        )))
    });
    pump(&editor, &mut visual);
    let (track, scene) = editor.read_with(&visual, |v, _| {
        let p = &v.state.as_ref().unwrap().project;
        (p.tracks()[0].id(), p.scenes()[0].id())
    });
    editor.update(&mut visual, |v, _| {
        assert!(v.enqueue(Request::Edit(
            ClipCommand::CopyArrangementAudioClipToSession { source, scene }.into()
        )))
    });
    pump(&editor, &mut visual);
    let (id, original) = editor.update(&mut visual, |v, cx| {
        let p = v.state.as_ref().unwrap().project.clone();
        let id = p.session_cell(track, scene).unwrap().clip_id().unwrap();
        v.mode = crate::editor::EditorMode::Session;
        v.session_grid.selected_cell = Some((track, scene));
        v.selected_clip = Some(id);
        cx.notify();
        (id, p)
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("audio-event-editor").is_some());
    assert!(visual.debug_bounds("audio-event-1-active").is_some());
    let original = if cycling {
        let center = visual
            .debug_bounds("session-audio-loop-toggle")
            .unwrap()
            .center();
        visual.simulate_mouse_down(center, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_up(center, MouseButton::Left, Modifiers::default());
        pump(&editor, &mut visual);
        let p = editor.read_with(&visual, |v, _| v.state.as_ref().unwrap().project.clone());
        assert!(p.session_audio_clip(id).unwrap().loop_range().is_some());
        p
    } else {
        original
    };
    select(&mut visual, 0.25, 0.75);
    visual.simulate_keystrokes("backspace");
    pump(&editor, &mut visual);
    let edited = editor.read_with(&visual, |v, _| v.state.as_ref().unwrap().project.clone());
    assert_eq!(edited.clip(source), original.clip(source));
    assert_eq!(
        edited.session_audio_clip(id).unwrap().launch_repeats(),
        cycling
    );
    assert!(visual.debug_bounds("audio-event-2-active").is_some());
    assert_eq!(
        edited
            .session_audio_clip(id)
            .unwrap()
            .placement()
            .unwrap()
            .audio_events()
            .events
            .len(),
        2
    );
    visual.simulate_keystrokes("cmd-z");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.state.as_ref().unwrap().project, original)
    });
    visual.simulate_keystrokes("cmd-shift-z");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.state.as_ref().unwrap().project, edited)
    });

    let selector: &'static str =
        Box::leak(format!("console-cell-{}-{}", track.value(), scene.value()).into_boxed_str());
    let from = visual
        .debug_bounds(selector)
        .expect("edited clip cell")
        .center();
    let mods = Modifiers::default();
    visual.simulate_mouse_down(from, MouseButton::Left, mods);
    visual.simulate_mouse_move(
        gpui::point(from.x + px(10.), from.y),
        MouseButton::Left,
        mods,
    );
    visual.run_until_parked();
    visual.simulate_keystrokes("tab");
    visual.run_until_parked();
    let to = editor.read_with(&visual, |view, _| {
        let lane = view.painted_track_drop_lane(track).unwrap();
        gpui::point(
            px(lane.left + lane.width * 0.8),
            px(lane.top + lane.height * 0.5),
        )
    });
    visual.simulate_mouse_move(to, MouseButton::Left, mods);
    visual.run_until_parked();
    assert!(visual.debug_bounds("clip-drop-preview").is_some());
    visual.simulate_mouse_up(to, MouseButton::Left, mods);
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        let p = &v.state.as_ref().unwrap().project;
        let copy = p
            .track(track)
            .unwrap()
            .clips()
            .iter()
            .find(|c| c.id() != source)
            .expect("returned audio clip");
        let body = edited.session_audio_clip(id).unwrap().placement().unwrap();
        assert_eq!(copy.audio_events(), body.audio_events());
        assert_eq!(copy.gain(), body.gain());
        assert_eq!(copy.fade(), body.fade());
        assert_eq!(
            copy.audio_event_root().domain.warp,
            body.audio_event_root().domain.warp
        );
        if warped {
            assert!(copy.audio_event_root().domain.warp.is_some());
            assert_eq!(copy.gain().millidb(), -6000);
        }
        assert_eq!(copy.duration(), body.duration());
        assert_eq!(copy.repeats(), body.repeats());
        assert_eq!(p.session_audio_clip(id), edited.session_audio_clip(id));
    });
}
