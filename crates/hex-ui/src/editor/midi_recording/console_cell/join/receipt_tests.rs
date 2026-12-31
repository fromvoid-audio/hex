//! Independent handoffs through real editor state and unordered audio receipts.
use super::*;
use hex_engine::session_playback::MAX_RECORDED_TRACKS;
use hex_project::{BeatTime, ClipCommand, Command, TrackCommand, TrackDeviceSlot};

#[gpui::test]
fn reordered_joins_retain_only_their_own_retry_and_survive_an_unrelated_undo(
    cx: &mut gpui::TestAppContext,
) {
    let fixture =
        crate::editor::worker_ui_fixture::open_with_setup(cx, false, true, None, false, |edit| {
            let mut project = edit(Command::from(TrackCommand::InsertTrackWithDevice {
                name: "keys".into(),
                before_track: None,
                slot: TrackDeviceSlot::Instrument,
                state: hex_project::test_instrument_state().unwrap(),
            }));
            let track = project.tracks()[0].id();
            for _ in project.scenes().len()..=MAX_RECORDED_TRACKS {
                project = edit(Command::from(ClipCommand::AddScene {
                    name: "scene".into(),
                }));
            }
            for scene in project.scenes().iter().take(MAX_RECORDED_TRACKS) {
                edit(Command::from(ClipCommand::CreateSessionMidiClip {
                    track,
                    scene: scene.id(),
                    name: "take".into(),
                    source_length: BeatTime::ONE,
                }));
            }
        });
    fixture.editor.update(cx, |view, _| {
        let project = Arc::clone(&view.state.as_ref().unwrap().project);
        let output = view
            .audio
            .as_ref()
            .unwrap()
            .control
            .output_identity()
            .unwrap();
        let track = project.tracks()[0].id();
        view.toggle_track_arm(track, view.project_generation, false);
        let scene = |i: usize| project.scenes()[i].id();
        for i in 0..MAX_RECORDED_TRACKS {
            let scene = scene(i);
            let serial = i as u64 + 1;
            view.session_grid.cell_joins.push(PendingJoin {
                track,
                scene,
                generation: view.project_generation,
                step: Join {
                    cell: RecordedCell {
                        serial,
                        track: track.value(),
                        scene: scene.value(),
                    },
                    clip: project
                        .session_cell(track, scene)
                        .unwrap()
                        .clip_id()
                        .unwrap(),
                    output,
                    ticket: Some(100 + serial),
                    punch: Some((0, 0)),
                },
            });
        }
        view.toggle_cell_recording(track, scene(MAX_RECORDED_TRACKS));
        assert!(
            view.error
                .take()
                .unwrap()
                .contains("all clip recording slots")
        );
        assert!(view.active_recording_cell().is_none());
        let receipt = |ticket, outcome| Some(ActionOutcomeReceipt { ticket, outcome });
        let other = receipt(91, ActionOutcome::Applied);
        let mut receipts = [
            receipt(104, ActionOutcome::Rejected(Rejection::UnknownClip)),
            receipt(102, ActionOutcome::Applied),
            other,
            receipt(103, ActionOutcome::Superseded),
            receipt(101, ActionOutcome::Rejected(Rejection::StreamActionBusy)),
        ];
        assert!(view.observe_cell_join(&mut receipts, false, None));
        assert_eq!(receipts, [None, None, other, None, None]);
        assert_eq!(view.session_grid.cell_joins.len(), MAX_RECORDED_TRACKS - 3);
        assert!(view.session_grid.cell_joins[0].step.ticket.is_none());
        assert_eq!(view.session_grid.cell_joins[1].step.ticket, Some(105));
        view.refresh_cell_feedback();
        assert_eq!(view.cell_feedback(track, scene(1)).unwrap().glyph(), "✓");
        assert_eq!(view.cell_feedback(track, scene(3)).unwrap().glyph(), "!");
        let mut edit = hex_project::Editor::new((*project).clone(), 4).unwrap();
        edit.execute(Command::from(ClipCommand::ClearSessionCell {
            track,
            scene: scene(4),
        }))
        .unwrap();
        view.reconcile_join_contents(edit.project(), false);
        assert_eq!(view.session_grid.cell_joins.len(), MAX_RECORDED_TRACKS - 4);
        let mut stale = [
            receipt(105, ActionOutcome::Applied),
            receipt(101, ActionOutcome::Applied),
        ];
        assert!(!view.observe_cell_join(&mut stale, false, None));
        assert!(stale.iter().all(Option::is_some));
        view.session_grid.cell_joins[0].step.ticket = Some(150);
        assert!(view.observe_cell_join(&mut [receipt(150, ActionOutcome::Applied)], false, None));
        assert_eq!(view.session_grid.cell_joins[0].scene, scene(5));
        view.stop();
        assert!(view.session_grid.cell_joins.is_empty());
    });
    fixture.finish(cx);
}
