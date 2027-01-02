//! The record button against a real audio output and project worker.
use super::*;
use crate::editor::{
    device_panel::tests::eq_ui_tests::{graph_layout_tests, held_pointer_tests},
    midi_canvas::creation_tests::{fixture, pump},
};
use gpui::{Modifiers, MouseButton, TestAppContext, VisualTestContext};
use hex_audio::{WorkerPreparedOutput, worker_fixture::HeadlessBackend};
use hex_engine::{LaunchQuantization, PlaybackCommand, SessionPlaybackCommand};
use hex_project::{ClipCommand, ClipId, Command, MidiCommand};
use std::time::Instant;

const BEAT: u64 = 24_000;

struct Jam {
    visual: VisualTestContext,
    editor: gpui::Entity<EditorView>,
    cx: TestAppContext,
    output: WorkerPreparedOutput,
    backend: HeadlessBackend,
    /// The first track has an arrangement clip at its start, the second is empty.
    tracks: [TrackId; 2],
    clips: [ClipId; 2],
}

impl Jam {
    fn new(cx: &mut TestAppContext) -> Self {
        let (mut visual, editor, _environment, _) = fixture(cx);
        let edit = |visual: &mut VisualTestContext, command: Command| {
            editor.update(visual, |view, _| {
                assert!(view.enqueue(Request::Edit(command)))
            });
            pump(&editor, visual);
        };
        edit(
            &mut visual,
            MidiCommand::AddMidiTrack {
                name: "empty".into(),
            }
            .into(),
        );
        edit(
            &mut visual,
            ClipCommand::AddScene {
                name: "scene".into(),
            }
            .into(),
        );
        let project = project(&editor, &visual);
        let scene = project.scenes()[0].id();
        let tracks = [project.tracks()[0].id(), project.tracks()[1].id()];
        for track in tracks {
            let create = ClipCommand::CreateSessionMidiClip {
                track,
                scene,
                name: "riff".into(),
                source_length: BeatTime::from_quarters(4).unwrap(),
            };
            edit(&mut visual, create.into());
        }
        let project = self::project(&editor, &visual);
        let clips = tracks.map(|track| {
            let cell = project.session_cell(track, scene).unwrap();
            cell.clip_id().unwrap()
        });
        editor.update(&mut visual, |view, cx| {
            view.mode = EditorMode::Session;
            cx.notify();
        });
        visual.run_until_parked();
        let (output, backend) = held_pointer_tests::attach_actual_output(&editor, cx, &mut visual);
        Self {
            visual,
            editor,
            cx: cx.clone(),
            output,
            backend,
            tracks,
            clips,
        }
    }

    fn project(&self) -> Arc<Project> {
        project(&self.editor, &self.visual)
    }

    fn press(&mut self, button: &'static str) {
        self.visual.run_until_parked();
        let bounds = self.visual.debug_bounds(button);
        let at = bounds
            .unwrap_or_else(|| panic!("{button} is not shown"))
            .center();
        let none = Modifiers::default();
        self.visual.simulate_mouse_down(at, MouseButton::Left, none);
        self.visual.simulate_mouse_up(at, MouseButton::Left, none);
        pump(&self.editor, &mut self.visual);
    }

    fn command(&mut self, command: PlaybackCommand) {
        self.editor.update(&mut self.visual, |view, _| {
            let control = &mut view.audio.as_mut().unwrap().control;
            control.command(command).unwrap();
        });
    }

    fn launch(&mut self, clip: ClipId) {
        self.editor.update(&mut self.visual, |view, _| {
            let revision = view.state.as_ref().unwrap().revision;
            let command = SessionPlaybackCommand::LaunchClip {
                clip,
                quantization: LaunchQuantization::Quarter,
            };
            view.queue_session_command(command, revision);
        });
    }

    /// Render until the output plays the current project. Launches need that.
    fn catch_up(&mut self) {
        let deadline = crate::test_wait::hang_deadline();
        while !self.editor.read_with(&self.visual, |view, _| {
            view.applied_project_revision() == view.state.as_ref().map(|state| state.revision)
        }) {
            held_pointer_tests::pump_output(
                &self.editor,
                &mut self.cx,
                &mut self.output,
                &mut self.backend,
            );
            self.visual.run_until_parked();
            assert!(Instant::now() < deadline, "the output never caught up");
        }
    }

    /// Render until the transport satisfies `done`.
    fn run_until(&mut self, what: &str, done: impl Fn(&TransportObservation) -> bool) {
        let deadline = crate::test_wait::hang_deadline();
        loop {
            // At 48 kHz one display interval contains about twelve 64-frame
            // callbacks. Check the transport after each one so stepping the
            // display less frequently never skips a requested boundary.
            for block in 0..12 {
                if block == 0 {
                    held_pointer_tests::pump_output(
                        &self.editor,
                        &mut self.cx,
                        &mut self.output,
                        &mut self.backend,
                    );
                } else {
                    self.backend.render(&mut [[0.0; 2]; 64]).unwrap();
                }
                let seen = self.editor.read_with(&self.visual, |view, _| {
                    view.audio_status().unwrap().transport_observation()
                });
                if seen.as_ref().is_some_and(&done) {
                    self.editor.update(&mut self.cx, |view, cx| {
                        if view.tick(cx) {
                            cx.notify();
                        }
                    });
                    self.visual.run_until_parked();
                    return;
                }
            }
            self.visual.run_until_parked();
            assert!(Instant::now() < deadline, "transport never reached {what}");
        }
    }

    fn status(&self) -> String {
        self.editor.read_with(&self.visual, |view, _| {
            assert_eq!(view.error, None);
            view.status.to_string()
        })
    }

    fn close(mut self) {
        self.editor.update(&mut self.visual, |view, _| {
            view.audio.take();
        });
        self.backend.close();
        drop(self.output);
    }
}

fn project(editor: &gpui::Entity<EditorView>, visual: &VisualTestContext) -> Arc<Project> {
    editor.read_with(visual, |view, _| {
        view.state.as_ref().unwrap().project.clone()
    })
}

#[gpui::test]
fn a_jam_armed_before_play_lands_where_it_was_heard(cx: &mut TestAppContext) {
    let _guard = graph_layout_tests::status_fixture_guard();
    let mut jam = Jam::new(cx);
    let before = jam.project();
    jam.press("session-jam-record");
    jam.run_until("the armed stop", |seen| !seen.playing);
    jam.command(PlaybackCommand::Play);
    jam.run_until("the first beat", |seen| seen.performance_frame > 100);
    // Launched during beat 0, so it is heard from beat 1.
    jam.launch(jam.clips[1]);
    jam.run_until("beat 2", |seen| seen.performance_frame > 2 * BEAT);
    assert_eq!(jam.project(), before, "nothing is written while recording");
    jam.press("session-jam-record");

    let after = jam.project();
    let [clip] = after.track(jam.tracks[1]).unwrap().midi_clips() else {
        panic!("one recorded clip");
    };
    assert_eq!((clip.name(), clip.start()), ("riff", BeatTime::ONE));
    assert_eq!(clip.playback_offset(), BeatTime::ZERO);
    assert!(clip.length() >= BeatTime::ONE && clip.length() < BeatTime::from_quarters(2).unwrap());
    // The other track played the arrangement and keeps it.
    assert_eq!(
        after.track(jam.tracks[0]).unwrap().midi_clips(),
        before.track(jam.tracks[0]).unwrap().midi_clips()
    );
    assert_eq!(after.session_cells(), before.session_cells());
    jam.editor.update(&mut jam.visual, |view, _| {
        assert!(view.enqueue(Request::Undo));
    });
    pump(&jam.editor, &mut jam.visual);
    let undone = jam.project();
    assert!(undone.track(jam.tracks[1]).unwrap().midi_clips().is_empty());
    jam.close();
}

#[gpui::test]
fn finishing_between_ticks_records_the_last_launch_through_the_callback_cut(
    cx: &mut TestAppContext,
) {
    let _guard = graph_layout_tests::status_fixture_guard();
    let mut jam = Jam::new(cx);
    jam.press("session-jam-record");
    jam.run_until("stopped", |seen| !seen.playing);
    jam.command(PlaybackCommand::Play);
    jam.run_until("first beat", |seen| seen.performance_frame > 100);
    jam.launch(jam.clips[1]);
    jam.run_until("last display tick", |seen| {
        seen.performance_frame >= BEAT - 128
    });
    // Let audio cross the launch boundary without an editor tick.
    for _ in 0..10 {
        jam.backend.render(&mut [[0.0; 2]; 64]).unwrap();
    }
    let cut = jam.editor.read_with(&jam.visual, |view, _| {
        view.audio_status()
            .unwrap()
            .transport_observation()
            .unwrap()
            .performance_frame
    });
    assert!(cut > BEAT);
    jam.press("session-jam-record");
    let project = jam.project();
    let [clip] = project.track(jam.tracks[1]).unwrap().midi_clips() else {
        panic!("expected the last launch")
    };
    assert_eq!(clip.start(), BeatTime::ONE);
    let end = BeatTime::from_raw(clip.start().raw() + clip.length().raw());
    assert_eq!(project.tempo_map().beat_to_frame(end).unwrap(), cut);
    jam.close();
}

#[gpui::test]
fn a_jam_over_arrangement_clips_waits_for_a_choice(cx: &mut TestAppContext) {
    let _guard = graph_layout_tests::status_fixture_guard();
    let mut jam = Jam::new(cx);
    let before = jam.project();
    for (button, written) in [
        ("session-jam-discard", false),
        ("session-jam-replace", true),
    ] {
        jam.press("session-jam-record");
        jam.command(PlaybackCommand::Play);
        jam.launch(jam.clips[0]);
        jam.run_until("beat 1", |seen| {
            seen.playing && seen.performance_frame > BEAT + BEAT / 2
        });
        jam.command(PlaybackCommand::Stop);
        jam.run_until("the stop", |seen| !seen.playing);
        assert_eq!(jam.project(), before);
        assert_eq!(
            jam.status(),
            "jam covers bar 1 · replaces 1 clip · click ✓ to write it or × to discard"
        );
        assert!(jam.visual.debug_bounds("session-jam-record").is_none());
        jam.press(button);
        let clips = jam.project();
        let clips = clips.track(jam.tracks[0]).unwrap().midi_clips();
        assert_eq!(clips.iter().any(|clip| clip.name() == "riff"), written);
        assert!(jam.visual.debug_bounds("session-jam-record").is_some());
    }
    jam.close();
}

#[gpui::test]
fn an_interrupted_jam_needs_confirmation_and_recovers_only_the_complete_part(
    cx: &mut TestAppContext,
) {
    let _guard = graph_layout_tests::status_fixture_guard();
    let mut jam = Jam::new(cx);
    let before = jam.project();
    jam.press("session-jam-record");
    jam.command(PlaybackCommand::Play);
    jam.run_until("the first beat", |seen| seen.performance_frame > 100);
    jam.launch(jam.clips[1]);
    jam.run_until("beat 2", |seen| seen.performance_frame > BEAT * 2);
    let through = jam.editor.update(&mut jam.visual, |view, cx| {
        let Phase::Recording(active) = &mut view.session_grid.jam.phase else {
            panic!("recording")
        };
        let through = active.capture.confirmed_end();
        active.capture.record(&[], true);
        assert!(view.tick_jam_recording());
        cx.notify();
        through
    });
    jam.visual.run_until_parked();
    assert_eq!(jam.project(), before);
    assert!(
        jam.status()
            .contains(&format!("incomplete from frame {through}"))
    );
    jam.press("session-jam-replace");
    let after = jam.project();
    let [clip] = after.track(jam.tracks[1]).unwrap().midi_clips() else {
        panic!("one recovered clip")
    };
    assert_eq!(clip.start(), BeatTime::ONE);
    let end = BeatTime::from_raw(clip.start().raw() + clip.length().raw());
    assert_eq!(after.tempo_map().beat_to_frame(end).unwrap(), through);
    jam.close();
}

#[gpui::test]
fn refused_placement_keeps_the_jam_and_can_write_selected_launches(cx: &mut TestAppContext) {
    use hex_engine::{AppliedSessionRouteTransition, SessionMidiOrigin};
    let _guard = graph_layout_tests::status_fixture_guard();
    let mut jam = Jam::new(cx);
    jam.catch_up();
    let before = jam.project();
    let start = SessionPerformanceClock {
        output_identity: 1,
        transport_epoch: 1,
        performance_frame: 0,
        content_frame: 0,
        loop_region: None,
    };
    let mut capture = SessionPerformanceCapture::new(
        &before,
        SessionPerformanceStart {
            clock: start,
            performance_beat: BeatTime::ZERO,
            routes: jam
                .tracks
                .map(|track| (track, AppliedSessionRouteTarget::Arrangement))
                .to_vec(),
        },
    );
    let count = hex_project::MAX_CLIPS;
    let mut previous = [AppliedSessionRouteTarget::Arrangement; 2];
    for i in 0..count {
        let index = usize::from(i + 1 == count);
        let beat = BeatTime::from_quarters(16 + i as u64).unwrap();
        let at = before.tempo_map().beat_to_frame(beat).unwrap();
        let target = AppliedSessionRouteTarget::SessionMidi {
            clip: jam.clips[index],
            origin: SessionMidiOrigin::launch(beat),
        };
        capture.record(
            &[DeliveredRouteTransition {
                output_identity: 1,
                transport_epoch: 1,
                transition: AppliedSessionRouteTransition {
                    track: jam.tracks[index],
                    scene: Some(before.scenes()[0].id()),
                    target,
                    previous: std::mem::replace(&mut previous[index], target),
                    beat,
                    performance_frame: at,
                    content_frame: at,
                    loop_pass: 0,
                },
            }],
            false,
        );
    }
    let end = (16 + count as u64) * BEAT;
    assert!(capture.observe(SessionPerformanceClock {
        performance_frame: end,
        content_frame: end,
        ..start
    }));
    assert_eq!(capture.first_unconfirmed_frame(), None);
    jam.editor.update(&mut jam.visual, |view, cx| {
        view.session_grid.jam.generation = view.project_generation;
        view.write_jam_recording(
            Box::new(super::Jam {
                capture,
                before: before.clone(),
                moves: Moves::Heard(None),
                interruption: None,
                preview_revision: None,
                can_split: false,
            }),
            false,
        );
        assert!(view.worker_requests_pending > 0);
        assert!(!view.status.starts_with("jam recorded"));
        cx.notify();
    });
    pump(&jam.editor, &mut jam.visual);
    assert_eq!(jam.project(), before);
    jam.editor.update(&mut jam.visual, |view, cx| {
        assert!(view.session_grid.jam.needs_confirmation());
        assert!(
            view.error
                .as_ref()
                .is_some_and(|e| e.contains("clip limit"))
        );
        view.tracks
            .selection
            .select(&before, jam.tracks[1], false, false);
        cx.notify();
    });
    jam.press("session-jam-selected");
    let after = jam.project();
    assert_eq!(after.track(jam.tracks[1]).unwrap().midi_clips().len(), 1);
    assert_eq!(
        after.track(jam.tracks[0]).unwrap().midi_clips(),
        before.track(jam.tracks[0]).unwrap().midi_clips()
    );
    assert!(jam.visual.debug_bounds("session-jam-replace").is_some());
    jam.press("session-jam-discard");
    jam.close();
}

#[gpui::test]
fn a_canceled_jam_changes_nothing(cx: &mut TestAppContext) {
    let _guard = graph_layout_tests::status_fixture_guard();
    let mut jam = Jam::new(cx);
    let before = jam.project();
    jam.press("session-jam-record");
    jam.command(PlaybackCommand::Play);
    jam.launch(jam.clips[1]);
    jam.run_until("beat 1", |seen| {
        seen.playing && seen.performance_frame > BEAT + BEAT / 2
    });
    jam.press("session-jam-discard");
    assert_eq!(jam.status(), "jam recording discarded");
    jam.command(PlaybackCommand::Stop);
    jam.run_until("the stop", |seen| !seen.playing);
    assert_eq!(jam.project(), before);
    assert!(jam.visual.debug_bounds("session-jam-discard").is_none());
    jam.close();
}

#[gpui::test]
fn a_jam_records_control_moves_with_its_clips(cx: &mut TestAppContext) {
    let _guard = graph_layout_tests::status_fixture_guard();
    let mut jam = Jam::new(cx);
    let before = jam.project();
    let [first, second] = jam.tracks;
    jam.press("session-jam-record");
    jam.run_until("the armed stop", |seen| !seen.playing);
    jam.command(PlaybackCommand::Play);
    jam.run_until("the first beat", |seen| seen.performance_frame > 100);
    jam.launch(jam.clips[1]);
    jam.run_until("beat 1", |seen| seen.performance_frame > BEAT);
    let gain = hex_project::TrackCommand::Gain {
        track: first,
        gain: 0.5,
    };
    jam.editor.update(&mut jam.visual, |view, _| {
        assert!(view.enqueue(Request::Edit(gain.into())));
    });
    pump(&jam.editor, &mut jam.visual);
    jam.run_until("beat 2", |seen| seen.performance_frame > 2 * BEAT);
    jam.command(PlaybackCommand::Stop);
    jam.run_until("the stop", |seen| !seen.playing);
    pump(&jam.editor, &mut jam.visual);

    let after = jam.project();
    assert_eq!(after.track(second).unwrap().midi_clips().len(), 1);
    let points = after.track(first).unwrap().gain_envelope();
    let level = before.track(first).unwrap().gain();
    let moved = points.iter().find(|point| point.gain == 0.5).unwrap();
    assert_eq!((points[0].beat, points[0].gain), (BeatTime::ZERO, level));
    assert!(moved.beat >= BeatTime::ONE && moved.beat < BeatTime::from_quarters(2).unwrap());
    assert_eq!(points.last().unwrap().gain, 0.5);
    jam.editor.update(&mut jam.visual, |view, _| {
        assert!(!view.has_capturable_automation(), "the moves are written");
        assert!(view.enqueue(Request::Undo));
    });
    pump(&jam.editor, &mut jam.visual);
    let undone = jam.project();
    assert!(undone.track(second).unwrap().midi_clips().is_empty());
    assert!(undone.track(first).unwrap().gain_envelope().is_empty());
    jam.close();
}

#[gpui::test]
fn a_removed_control_leaves_the_choice_to_write_the_clips(cx: &mut TestAppContext) {
    let _guard = graph_layout_tests::status_fixture_guard();
    let mut jam = Jam::new(cx);
    let add = hex_project::TrackCommand::AddTrack {
        name: "extra".into(),
    };
    let edit = |jam: &mut Jam, command: hex_project::TrackCommand| {
        jam.editor.update(&mut jam.visual, |view, _| {
            assert!(view.enqueue(Request::Edit(command.into())));
        });
        pump(&jam.editor, &mut jam.visual);
    };
    edit(&mut jam, add);
    jam.catch_up();
    let extra = jam.project().tracks()[2].id();
    jam.press("session-jam-record");
    jam.command(PlaybackCommand::Play);
    jam.launch(jam.clips[1]);
    jam.run_until("beat 1", |seen| {
        seen.playing && seen.performance_frame > BEAT
    });
    let gain = hex_project::TrackCommand::Gain {
        track: extra,
        gain: 0.5,
    };
    edit(&mut jam, gain);
    edit(&mut jam, hex_project::TrackCommand::RemoveTrack(extra));
    jam.run_until("beat 2", |seen| seen.performance_frame > 2 * BEAT);
    let before = jam.project();
    jam.command(PlaybackCommand::Stop);
    jam.run_until("the stop", |seen| !seen.playing);
    assert_eq!(jam.project(), before);
    assert_eq!(
        jam.status(),
        "control moves not recorded · a moved control was removed · click ✓ to write only the launches or × to discard"
    );
    jam.press("session-jam-replace");
    let after = jam.project();
    assert_eq!(after.track(jam.tracks[1]).unwrap().midi_clips().len(), 1);
    jam.close();
}

#[gpui::test]
fn a_midi_pad_stops_the_clips_of_a_jam_on_the_grid(cx: &mut TestAppContext) {
    use hex_project::ConsolePadAction;
    let _guard = graph_layout_tests::status_fixture_guard();
    let mut jam = Jam::new(cx);
    let press = |jam: &mut Jam, action| {
        jam.editor.update(&mut jam.visual, |view, _| {
            view.session_grid.quantization = LaunchQuantization::Quarter;
            view.trigger_console_action(action);
            assert_eq!(view.error, None, "{action:?} was refused");
        });
    };
    jam.press("session-jam-record");
    jam.run_until("the armed stop", |seen| !seen.playing);
    jam.command(PlaybackCommand::Play);
    jam.run_until("the first beat", |seen| seen.performance_frame > 100);
    // This output has no prepared source, which a launch by hand asks for.
    jam.launch(jam.clips[1]);
    jam.run_until("beat 1", |seen| seen.performance_frame > BEAT);
    press(&mut jam, ConsolePadAction::StopAll);
    jam.run_until("beat 3", |seen| seen.performance_frame > 3 * BEAT);
    jam.press("session-jam-record");
    // Stopping every track also cuts the arrangement clip of the first one.
    jam.press("session-jam-replace");
    let after = jam.project();
    let clips = after.track(jam.tracks[1]).unwrap().midi_clips();
    let [clip] = clips else {
        panic!("one recorded clip, not {}: {}", clips.len(), jam.status());
    };
    assert_eq!(
        (clip.start(), clip.length()),
        (BeatTime::ONE, BeatTime::ONE)
    );
    jam.close();
}

#[gpui::test]
fn a_midi_pad_launches_a_clip_like_its_button(cx: &mut TestAppContext) {
    use crate::editor::worker_ui_fixture::open_with_setup;
    let mut clip = None;
    let fixture = open_with_setup(cx, false, true, None, false, |edit| {
        let add = MidiCommand::AddMidiTrack { name: "pad".into() };
        edit(add.into());
        let add = ClipCommand::AddScene {
            name: "scene".into(),
        };
        let project = edit(add.into());
        let (track, scene) = (project.tracks()[0].id(), project.scenes()[0].id());
        let create = ClipCommand::CreateSessionMidiClip {
            track,
            scene,
            name: "riff".into(),
            source_length: BeatTime::ONE,
        };
        let project = edit(create.into());
        clip = project.session_cell(track, scene).unwrap().clip_id();
    });
    let clip = clip.unwrap();
    let editor = fixture.editor.clone();
    editor.update(cx, |view, _| {
        view.session_grid.quantization = LaunchQuantization::Quarter;
        view.trigger_console_action(hex_project::ConsolePadAction::LaunchClip(clip));
        assert_eq!(view.error, None);
        let queued = view.audio_pub.pending_audio_commands.front().unwrap();
        assert!(matches!(
            queued.action,
            hex_engine::PlaybackAction::LaunchAndPlay(
                SessionPlaybackCommand::LaunchClipWithNoteChase {
                    clip: launched,
                    quantization: LaunchQuantization::Quarter,
                    ..
                }
            ) if launched == clip
        ));
    });
    fixture.finish(cx);
}

fn assert_playing(jam: &Jam, track: TrackId, clip: ClipId) {
    let route = jam.editor.read_with(&jam.visual, |v, _| {
        let mut entries: [_; hex_audio::prepared::SESSION_ROUTE_CAPACITY] =
            std::array::from_fn(|_| SessionRouteEntry::default());
        let snapshot = v
            .audio_status()
            .unwrap()
            .session_routes(&mut entries)
            .unwrap();
        entries[..snapshot.count]
            .iter()
            .find(|row| row.track_id == track.value())
            .map(|row| row.owner)
    });
    assert_eq!(
        route,
        Some(SessionRouteOwner::Session {
            clip_id: clip.value()
        })
    );
}

#[gpui::test]
fn a_track_added_during_a_jam_records_from_its_first_launch(cx: &mut TestAppContext) {
    let _guard = graph_layout_tests::status_fixture_guard();
    let mut jam = Jam::new(cx);
    let edit = |jam: &mut Jam, cmd: Command| {
        jam.editor.update(&mut jam.visual, |view, _| {
            assert!(view.enqueue(Request::Edit(cmd)))
        });
        pump(&jam.editor, &mut jam.visual);
        jam.catch_up();
    };
    jam.press("session-jam-record");
    jam.command(PlaybackCommand::Play);
    jam.launch(jam.clips[1]);
    jam.run_until("existing phrase", |seen| {
        seen.playing && seen.performance_frame > BEAT
    });
    let scene = jam.project().scenes()[0].id();
    edit(
        &mut jam,
        MidiCommand::AddMidiTrack {
            name: "New synth".into(),
        }
        .into(),
    );
    let track = jam.project().tracks()[2].id();
    edit(
        &mut jam,
        ClipCommand::CreateSessionMidiClip {
            track,
            scene,
            name: "Riff B".into(),
            source_length: BeatTime::from_quarters(4).unwrap(),
        }
        .into(),
    );
    let clip = jam
        .project()
        .session_cell(track, scene)
        .unwrap()
        .clip_id()
        .unwrap();
    jam.launch(clip);
    jam.run_until("added phrase", |seen| {
        seen.playing && seen.performance_frame > 3 * BEAT
    });
    assert_playing(&jam, track, clip);
    let before = jam.project();
    jam.command(PlaybackCommand::Stop);
    jam.run_until("stopped", |seen| !seen.playing);
    // The transport stopped at the callback. Placement completes on the worker.
    pump(&jam.editor, &mut jam.visual);
    let after = jam.project();
    let [placed] = after.track(track).unwrap().midi_clips() else {
        panic!(
            "expected the new phrase, got {} clips · {}",
            after.track(track).unwrap().midi_clips().len(),
            jam.status()
        );
    };
    assert_eq!(placed.name(), "Riff B");
    assert_eq!(placed.start(), BeatTime::from_quarters(2).unwrap());
    assert_eq!(after.track(jam.tracks[1]).unwrap().midi_clips().len(), 1);
    jam.editor.update(&mut jam.visual, |view, _| {
        assert!(view.enqueue(Request::Undo));
    });
    pump(&jam.editor, &mut jam.visual);
    // Undo restores the content without recycling the recorded clip IDs.
    let mut expected = before.snapshot();
    expected.next_id = after.next_identity();
    assert!(expected.next_id > before.next_identity());
    assert_eq!(jam.project().snapshot(), expected);
    jam.close();
}
