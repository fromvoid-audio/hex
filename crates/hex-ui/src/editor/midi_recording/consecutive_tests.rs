//! Real Console record action, direct callback and resident worker.
use super::*;
use crate::editor::worker_ui_fixture::{WorkerUiFixture, open_with_setup};
use gpui::TestAppContext;
use hex_engine::LaunchQuantization;
use hex_project::{BeatTime, ClipCommand, TrackCommand, TrackDeviceSlot};
use std::time::Instant;

fn render(set: &mut WorkerUiFixture, mut frames: u64) {
    while frames > 0 {
        let n = frames.min(256) as usize;
        set.backend
            .render_direct(&mut [[0.0; 2]; 256][..n], &mut [0.0; 512][..2 * n])
            .unwrap();
        frames -= n as u64;
    }
}

fn wait(
    set: &mut WorkerUiFixture,
    cx: &mut TestAppContext,
    what: &str,
    done: impl Fn(&EditorView) -> bool,
) {
    let end = crate::test_wait::hang_deadline();
    loop {
        render(set, 64);
        let ready = set.editor.update(cx, |v, cx| {
            v.tick(cx);
            assert!(v.error.is_none(), "{what}: {:?}", v.error);
            assert!(
                Instant::now() < end,
                "{what} stalled: {:?} {}",
                v.midi_editor.recorder.mode,
                v.status
            );
            done(v)
        });
        if ready {
            return;
        }
        std::thread::yield_now();
    }
}

#[gpui::test]
fn successive_console_takes_keep_their_own_pitches_and_launch_only_the_last_cell(
    cx: &mut TestAppContext,
) {
    const WIDTH: u64 = 3_000;
    let mut set = open_with_setup(cx, false, true, None, false, |edit| {
        let p = edit(
            TrackCommand::InsertTrackWithDevice {
                name: "keys".into(),
                before_track: None,
                slot: TrackDeviceSlot::Instrument,
                state: hex_project::test_instrument_state().unwrap(),
            }
            .into(),
        );
        for i in p.scenes().len()..17 {
            edit(
                ClipCommand::AddScene {
                    name: format!("take {i}"),
                }
                .into(),
            );
        }
    });
    let editor = set.editor.clone();
    let (track, scenes) = editor.update(cx, |v, _| {
        v.mode = EditorMode::Session;
        v.session_grid.quantization = LaunchQuantization::ThirtySecond;
        let p = &v.state.as_ref().unwrap().project;
        let track = p.tracks()[0].id();
        let scenes: Vec<_> = p.scenes().iter().map(|s| s.id()).collect();
        v.toggle_track_arm(track, v.project_generation, false);
        v.toggle_cell_recording(track, scenes[0]);
        (track, scenes)
    });
    wait(&mut set, cx, "capture", |v| {
        v.midi_editor.recorder.take.is_some()
    });
    let (input, first) = editor.read_with(cx, |v, _| {
        let r = &v.midi_editor.recorder;
        (
            r.input.clone().unwrap(),
            r.take.as_ref().unwrap().first_frame(),
        )
    });
    for i in 0..16 {
        let scene = scenes[i];
        let pitch = 48 + i as u8;
        input.set_key(0, Some((pitch, 100, i as u64 + 1))).unwrap();
        render(&mut set, 256);
        input.set_key(0, None).unwrap();
        render(&mut set, 256);
        let ahead = editor.update(cx, |v, cx| {
            v.tick(cx);
            assert_eq!(v.active_recording_cell(), Some((track, scene)));
            let (preview, _) = v
                .live_midi_recording_preview_for_cell(track, scene, None)
                .unwrap();
            assert_eq!(preview.start_frame, first + i as u64 * WIDTH);
            assert_eq!(
                preview.cell_notes().map(|n| n.2).collect::<Vec<_>>(),
                [pitch]
            );
            assert!(v.state.as_ref().unwrap().project.session_cells().is_empty());
            if i == 0 {
                v.toggle_cell_recording(track, scenes[2]);
                assert!(v.error.is_none(), "could not queue a switch: {:?}", v.error);
                v.toggle_cell_recording(track, scenes[2]);
                assert!(v.error.is_none());
            }
            if i == 2 || i == 15 {
                v.toggle_cell_recording(track, if i == 2 { scenes[0] } else { scenes[16] });
                assert!(v.error.take().is_some());
            }
            v.toggle_cell_recording(track, if i < 15 { scenes[i + 1] } else { scene });
            assert!(v.error.is_none(), "{:?}", v.error);
            assert_eq!(v.active_recording_cell(), Some((track, scene)));
            let at = v.audio_status().unwrap().performance_frame.load(Acquire);
            first + (i as u64 + 1) * WIDTH - at
        });
        // The entire cut and the beginning of the next cell go by without
        // a paint, worker request or poll. Delivery decides where notes go.
        render(&mut set, ahead + 128);
    }
    let idle = |v: &EditorView| {
        !v.midi_editor.recorder.blocks_edits()
            && !v.edit_pending()
            && !v.audio_publication_pending()
            && v.recording_cell().is_none()
    };
    wait(&mut set, cx, "final join", |v| {
        idle(v) && v.state.as_ref().unwrap().project.session_cells().len() == 16
    });
    editor.read_with(cx, |v, _| {
        let p = &v.state.as_ref().unwrap().project;
        for (i, &scene) in scenes.iter().take(16).enumerate() {
            let id = p.session_cell(track, scene).unwrap().clip_id().unwrap();
            let source = p.midi_source(id).unwrap();
            assert_eq!(source.loop_end(), BeatTime::from_ratio(1, 8).unwrap());
            assert_eq!(source.notes().len(), 1);
            assert_eq!(source.notes()[0].pitch(), 48 + i as u8);
            assert_eq!(source.notes()[0].start(), BeatTime::ZERO);
            if i == 15 {
                let routes = v.current_route_snapshot().unwrap();
                let entry = v
                    .session_grid
                    .routes
                    .entry_for_track(routes, true, track.value())
                    .unwrap();
                assert_eq!(
                    entry.owner,
                    hex_audio::prepared::SessionRouteOwner::Session {
                        clip_id: id.value()
                    }
                );
            }
        }
    });
    editor.update(cx, |v, _| assert!(v.enqueue(Request::Undo)));
    wait(&mut set, cx, "undo", |v| {
        idle(v) && v.state.as_ref().unwrap().project.session_cells().len() == 15
    });
    editor.read_with(cx, |v, _| {
        let p = &v.state.as_ref().unwrap().project;
        assert!(p.session_cell(track, scenes[15]).is_none());
        assert!(p.session_cell(track, scenes[14]).is_some());
    });
    set.finish(cx);
}
