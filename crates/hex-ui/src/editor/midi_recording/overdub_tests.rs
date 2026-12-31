//! Real Console record action, direct callback and resident worker.
use super::*;
use crate::editor::worker_ui_fixture::{WorkerUiFixture, open_with_setup};
use gpui::TestAppContext;
use hex_engine::{LaunchQuantization, SessionPlaybackCommand};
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
fn record_rehearse_resume_and_undo_follow_the_same_playing_clip(cx: &mut TestAppContext) {
    const WIDTH: u64 = 750;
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
        let track = p.tracks()[0].id();
        let scene = p.scenes()[0].id();
        let length = BeatTime::from_ratio(1, 32).unwrap();
        let p = edit(
            ClipCommand::CreateSessionMidiClip {
                track,
                scene,
                name: "verse".into(),
                source_length: length,
            }
            .into(),
        );
        let clip = p.session_cell(track, scene).unwrap().clip_id().unwrap();
        edit(
            ClipCommand::SetSessionMidiClipSource {
                clip,
                source_length: length,
                source_start: BeatTime::ZERO,
                loop_start: BeatTime::ZERO,
                loop_end: length,
                looping: true,
            }
            .into(),
        );
    });
    let editor = set.editor.clone();
    let (track, scene, clip) = editor.update(cx, |v, _| {
        v.mode = EditorMode::Session;
        let s = v.state.as_ref().unwrap();
        let revision = s.revision;
        let track = s.project.tracks()[0].id();
        let scene = s.project.scenes()[0].id();
        let clip = s
            .project
            .session_cell(track, scene)
            .unwrap()
            .clip_id()
            .unwrap();
        v.toggle_track_arm(track, v.project_generation, false);
        v.select_session_midi(track, scene, clip);
        v.recording.mode.set_midi_record(true);
        v.recording.mode.set_midi_overdub(true);
        v.queue_session_launch_batch(
            SessionPlaybackCommand::LaunchClip {
                clip,
                quantization: LaunchQuantization::Immediate,
            },
            revision,
        );
        (track, scene, clip)
    });
    let playing = |v: &EditorView| {
        v.audio_status().is_some_and(|s| s.playing.load(Acquire))
            && v.current_route_snapshot().is_some_and(|r| {
                v.session_grid
                    .routes
                    .entry_for_track(r, true, track.value())
                    .is_some_and(|e| {
                        e.owner
                            == (hex_audio::prepared::SessionRouteOwner::Session {
                                clip_id: clip.value(),
                            })
                    })
            })
    };
    wait(&mut set, cx, "launch", |v| {
        playing(v) && !v.audio_publication_pending()
    });
    let committed = |v: &EditorView, n: usize| {
        playing(v)
            && !v.midi_editor.recorder.blocks_edits()
            && !v.edit_pending()
            && !v.audio_publication_pending()
            && v.state
                .as_ref()
                .unwrap()
                .project
                .session_midi_clip(clip)
                .unwrap()
                .source()
                .notes()
                .len()
                == n
    };
    for (base, passes) in [(0usize, 4usize), (4, 1)] {
        editor.update(cx, |v, _| {
            v.select_session_midi(track, scene, clip);
            v.toggle_normal_record();
        });
        wait(&mut set, cx, "arm", |v| {
            v.midi_editor.recorder.take.is_some()
        });
        let (input, until) = editor.read_with(cx, |v, _| {
            let rec = &v.midi_editor.recorder;
            let first = rec.binding.as_ref().unwrap().end_frame();
            let at = v.audio_status().unwrap().performance_frame.load(Acquire);
            assert!(rec.target.unwrap().capture.end_frame >= first + 4 * WIDTH);
            (rec.input.clone().unwrap(), first.saturating_sub(at))
        });
        render(&mut set, until + 128);
        // No editor or worker drain until all four passes have sounded.
        for i in 0..passes {
            let n = base + i;
            input
                .set_key(0, Some((60 + n as u8, 100, n as u64 + 1)))
                .unwrap();
            render(&mut set, 96);
            input.set_key(0, None).unwrap();
            render(&mut set, WIDTH - 96);
        }
        editor.update(cx, |v, cx| {
            v.tick(cx);
            assert!(playing(v));
            let (preview, visible) = v
                .live_midi_recording_preview_for_cell(track, scene, Some(clip))
                .unwrap();
            let spans = preview.cell_notes().collect::<Vec<_>>();
            assert_eq!(spans.len(), passes);
            assert!(
                spans
                    .iter()
                    .all(|&(a, b, _, _)| a >= preview.start_frame && b <= visible && b > a)
            );
            assert!(
                spans
                    .iter()
                    .all(|span| span.0 == spans[0].0 && span.1 == spans[0].1)
            );
            v.toggle_normal_record();
        });
        wait(&mut set, cx, "rehearse", |v| committed(v, base + passes));
        render(&mut set, WIDTH * 2);
        editor.update(cx, |v, cx| {
            v.tick(cx);
            assert!(committed(v, base + passes));
        });
    }
    for (action, count) in [
        (Request::Undo, 4),
        (Request::Undo, 3),
        (Request::Redo, 4),
        (Request::Redo, 5),
    ] {
        editor.update(cx, |v, _| assert!(v.enqueue(action)));
        wait(&mut set, cx, "layer history", |v| committed(v, count));
        editor.read_with(cx, |v, _| {
            let notes = v
                .state
                .as_ref()
                .unwrap()
                .project
                .session_midi_clip(clip)
                .unwrap()
                .source()
                .notes();
            for pitch in 60..60 + count as u8 {
                assert!(notes.iter().any(|note| note.pitch() == pitch));
            }
        });
    }

    // Leave Record on. At the reservation limit the endpoint ends the
    // take itself, without a second press. Playback stays in rehearsal.
    editor.update(cx, |v, _| {
        v.select_session_midi(track, scene, clip);
        v.toggle_normal_record();
    });
    wait(&mut set, cx, "arm last take", |v| {
        v.midi_editor.recorder.take.is_some()
    });
    let remaining = editor.read_with(cx, |v, _| {
        let rec = &v.midi_editor.recorder;
        let end = rec.target.unwrap().capture.end_frame;
        let at = v.audio_status().unwrap().performance_frame.load(Acquire);
        end - at
    });
    render(&mut set, remaining + 128);
    editor.update(cx, |v, cx| {
        v.tick(cx);
        assert!(playing(v));
        assert!(
            !v.recording.mode.normal_record_enabled(),
            "a full loop reservation must not automatically request a second take"
        );
    });
    wait(&mut set, cx, "empty take", |v| committed(v, 5));
}
