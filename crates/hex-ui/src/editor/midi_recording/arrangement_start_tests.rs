//! Exercise both edges through the editor, including time between editor polls.
use super::*;
use gpui::{AppContext as _, TestAppContext};
use hex_project::Command;

#[gpui::test]
fn rolling_punch_keeps_the_first_short_key(cx: &mut TestAppContext) {
    record_keys(cx, true, false, 1024);
}
#[gpui::test]
fn rolling_count_records_from_the_scheduled_beat(cx: &mut TestAppContext) {
    record_keys(cx, true, true, 4096);
}
#[gpui::test]
fn stopped_count_captures_the_first_playing_block(cx: &mut TestAppContext) {
    record_keys(cx, false, true, 4096);
}
#[gpui::test]
fn play_on_record_keeps_the_first_key(cx: &mut TestAppContext) {
    record_keys(cx, false, false, 1024);
}

#[gpui::test]
fn default_grid_snaps_the_committed_note_and_preserves_its_length(cx: &mut TestAppContext) {
    capture(cx, false, false, 1024, true);
}

fn record_keys(cx: &mut TestAppContext, rolling: bool, count: bool, step: u64) {
    capture(cx, rolling, count, step, false);
}

fn capture(cx: &mut TestAppContext, rolling: bool, count: bool, step: u64, default_grid: bool) {
    let mut fixture = crate::editor::worker_ui_fixture::open_with_section_support(
        cx,
        vec![Command::from(
            hex_project::TrackCommand::InsertTrackWithDevice {
                name: "keys".into(),
                before_track: None,
                slot: hex_project::TrackDeviceSlot::Instrument,
                state: hex_project::test_instrument_state().unwrap(),
            },
        )],
        false,
        true,
    );
    let editor = fixture.editor.clone();
    editor.update(cx, |v, cx| {
        v.mode = EditorMode::Arrangement;
        // Compare both edges against the input clock without snapping on commit.
        if !default_grid {
            v.set_input_quantization(hex_project::InputQuantization::Off);
        }
        v.settings.playback.preferences.start_playback_on_record = true;
        let track = v.state.as_ref().unwrap().project.tracks()[0].id();
        v.toggle_track_arm(track, v.project_generation, false);
        v.recording.computer_keyboard.enabled = true;
        v.tick_computer_keyboard();
        cx.notify();
    });
    let clock = |cx: &TestAppContext| {
        editor.read_with(cx, |v, _| {
            let s = v.audio_status().unwrap();
            (
                s.performance_frame.load(Acquire),
                s.position.load(Acquire),
                s.playing.load(Acquire),
            )
        })
    };
    for _ in 0..800 {
        fixture
            .backend
            .render_direct(&mut [[0.0; 2]; 64], &mut [0.0; 128])
            .unwrap();
        if editor.update(cx, |v, cx| {
            v.tick(cx);
            v.recording.computer_keyboard.input.is_some()
        }) {
            break;
        }
        std::thread::yield_now();
    }

    let key = |cx: &mut TestAppContext, name: &str, down: bool| {
        let accepted = cx
            .update_window(fixture.handle, |_, window, cx| {
                editor.update(cx, |v, cx| {
                    v.focus.focus(window);
                    let e = gpui::KeyDownEvent {
                        keystroke: gpui::Keystroke::parse(name).unwrap(),
                        is_held: false,
                    };
                    let accepts =
                        v.computer_keyboard_accepts(name, gpui::Modifiers::default(), window, cx);
                    if down {
                        v.computer_keyboard_down(&e, window, cx);
                        accepts
                    } else {
                        v.computer_keyboard_up(name)
                    }
                })
            })
            .unwrap();
        assert!(accepted, "key should reach live keyboard");
    };
    if rolling {
        editor.update(cx, |v, _| v.toggle_play());
        for i in 0..3000 {
            if clock(cx).1 >= 84_000 {
                break;
            }
            fixture
                .backend
                .render_direct(&mut [[0.0; 2]; 64], &mut [0.0; 128])
                .unwrap();
            if i % 16 == 0 {
                editor.update(cx, |v, cx| v.tick(cx));
            }
        }
        assert_eq!(clock(cx).1, 84_032);
    }

    editor.update(cx, |v, cx| {
        v.tick(cx);
        if count {
            v.toggle_pre_roll();
        }
        assert_eq!(v.pre_roll_enabled(), count);
        v.toggle_normal_record();
    });
    // 48 kHz, 120 BPM. The rolling count starts at 96,000 and lasts one bar.
    let target = if !rolling {
        0
    } else if count {
        192_000
    } else {
        84_032
    };
    // Also cover a held gate that spans several editor polls.
    let release = if rolling && count { 8192 } else { 384 };
    let mut hits = 0;
    let mut onset = None;
    for block in 1..=4200u64 {
        let (_, at, playing) = clock(cx);
        if playing && at >= target {
            match at - target {
                0 | 64 if hits == 0 => {
                    onset = Some(at);
                    key(cx, "a", true);
                    hits += 1;
                }
                offset if offset == release => {
                    key(cx, "a", false);
                    hits += 1;
                }
                12288 => {
                    key(cx, "g", true);
                    hits += 1;
                }
                16384 => {
                    key(cx, "g", false);
                    hits += 1;
                }
                _ => {}
            }
        }
        fixture
            .backend
            .render_direct(&mut [[0.0; 2]; 64], &mut [0.0; 128])
            .unwrap();
        let (_, frame, playing) = clock(cx);
        let elapsed = if rolling { frame } else { block * 64 };
        if elapsed.is_multiple_of(step) {
            editor.update(cx, |v, cx| v.tick(cx));
        }
        if playing && frame > target + 24576 {
            break;
        }
    }
    assert_eq!(hits, 4);
    let (first, notes) = editor.update(cx, |view, cx| {
        view.tick(cx);
        let take = view
            .midi_editor
            .recorder
            .take
            .as_ref()
            .expect("active take");
        (
            take.first_frame(),
            take.notes()
                .iter()
                .map(|n| (n.pitch, n.start_frame, n.end_frame))
                .collect::<Vec<_>>(),
        )
    });
    let onset = onset.unwrap();
    assert!(onset == target || (!rolling && onset == 64));
    assert_eq!(
        (first, &notes),
        (
            target,
            &vec![
                (60, onset, target + release),
                (67, target + 12288, target + 16384)
            ]
        )
    );
    // Finish the take and compare the committed notes with the preview.
    editor.update(cx, |v, _| v.toggle_normal_record());
    for _ in 0..2000 {
        fixture
            .backend
            .render_direct(&mut [[0.0; 2]; 64], &mut [0.0; 128])
            .unwrap();
        if editor.update(cx, |v, cx| {
            v.tick(cx);
            !v.midi_editor.recorder.blocks_edits()
                && !v.edit_pending()
                && !v.state.as_ref().unwrap().project.tracks()[0]
                    .midi_clips()
                    .is_empty()
        }) {
            break;
        }
        std::thread::yield_now();
    }
    editor.read_with(cx, |v, _| {
        let project = &v.state.as_ref().unwrap().project;
        let clips = project.tracks()[0].midi_clips();
        assert_eq!(clips.len(), 1, "{:?}", v.error);
        let clip = &clips[0];
        let saved = clip
            .source()
            .notes()
            .iter()
            .map(|note| {
                let at = clip.start().raw() + note.start().raw();
                let frame = |beat| {
                    project
                        .tempo_map()
                        .beat_to_frame(hex_project::BeatTime::from_raw(beat))
                        .unwrap()
                };
                (note.pitch(), frame(at), frame(at + note.duration().raw()))
            })
            .collect::<Vec<_>>();
        if default_grid {
            // At 120 BPM the active sixteenth-note grid is 6,000 frames.
            assert_eq!(saved, [(60, onset, release), (67, 12_000, 16_096)]);
        } else {
            assert_eq!(saved, notes);
        }
    });
}
