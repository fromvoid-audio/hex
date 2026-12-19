use super::*;
use hex_project::{Command, Created, Editor, GainInterpolation, Project};
fn point(raw: u64, gain: f32) -> GainPoint {
    GainPoint {
        incoming_gain: None,
        beat: BeatTime::from_raw(raw),
        gain,
        outgoing: GainInterpolation::Linear,
    }
}
fn project() -> (Project, TrackId, TrackId) {
    let mut editor = Editor::new(Project::new(48000).unwrap(), 8).unwrap();
    let Created::Track(a) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "first".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    let Created::Track(b) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "second".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    editor
        .execute(Command::from(
            hex_project::AutomationCommand::ReplaceTrackGainEnvelope {
                track: a,
                points: vec![
                    point(1, 0.5),
                    point(2, 1.5),
                    point(BeatTime::ONE.raw(), 0.0),
                ],
            },
        ))
        .unwrap();
    (editor.project().clone(), a, b)
}
#[cfg(all(test, not(feature = "ui-test-support")))]
mod unit_tests {
    use super::*;

    #[test]
    fn occupied_move_refuses_complete_candidate_without_losing_either_authored_point() {
        let original = vec![point(1, 0.5), point(2, 1.5)];
        assert!(replacement(&original, Some(BeatTime::from_raw(1)), point(2, 0.25)).is_err());
        assert_eq!(original[0].gain, 0.5);
        assert_eq!(original[1].gain, 1.5);
        let moved = replacement(&original, Some(BeatTime::from_raw(1)), point(3, 0.25)).unwrap();
        let (project, id, _) = project();
        let mut editor = Editor::new(project, 8).unwrap();
        let before = editor.project().clone();
        editor
            .execute(Command::from(
                hex_project::AutomationCommand::ReplaceTrackGainEnvelope {
                    track: id,
                    points: moved.clone(),
                },
            ))
            .unwrap();
        assert_eq!(editor.project().track(id).unwrap().gain_envelope(), moved);
        assert!(editor.undo());
        assert_eq!(editor.project(), &before);
    }

    #[test]
    fn free_geometry_preserves_raw_keys_and_snap_respects_time_viewport() {
        let (project, _, _) = project();
        let viewport = Viewport {
            start: 24000,
            length: 48000,
        };
        let rect = [100.0, 20.0, 200.0, 40.0];
        assert_eq!(
            pointer_beat(
                &project,
                super::super::super::musical_time::SnapGrid::Off,
                viewport,
                rect,
                200.0
            )
            .unwrap(),
            BeatTime::from_quarters(2).unwrap()
        );
        assert_eq!(pointer_gain(rect, 20.0), 2.0);
        assert_eq!(pointer_gain(rect, 60.0), 0.0);
        let unity_display = gain_display_position(1.0);
        assert!(
            (unity_display - 0.812).abs() < 1.0e-2,
            "track gain 0 dB matches track volume slider scale: {unity_display}"
        );
        let unity_y = rect[1] + rect[3] * (1.0 - unity_display);
        assert!((pointer_gain(rect, unity_y) - 1.0).abs() < 1.0e-4);
        assert!(gain_display_position(0.125_892_54) > 0.24);
        assert!(gain_display_position(0.015_848_932) > 0.15);
        assert!((gain_display_position(0.000_251_188_64) - 0.05).abs() < 1.0e-3);
        let raw = BeatTime::from_raw(2);
        let mut lane = GainLane {
            track: Some(project.tracks()[0].id()),
            selected: Some(raw),
            ..Default::default()
        };
        lane.reconcile(0, 1, &project, false);
        assert_eq!(lane.selected, Some(raw));
    }

    #[test]
    fn generation_revision_and_owner_changes_cancel_drafts_without_reinterpreting_ids() {
        let (project, a, b) = project();
        let draft = Draft {
            generation: 0,
            revision: 1,
            track: a,
            from: Some(BeatTime::from_raw(1)),
            point: point(1, 0.75),
            pointer: None,
            snap: None,
            snap_release_pos: None,
        };
        for (generation, revision, replaced) in [(1, 1, false), (0, 2, false), (0, 1, true)] {
            let mut lane = GainLane {
                track: Some(a),
                draft: Some(draft),
                ..Default::default()
            };
            lane.reconcile(generation, revision, &project, replaced);
            assert!(lane.draft.is_none());
        }
        let mut lane = GainLane {
            track: Some(a),
            draft: Some(draft),
            ..Default::default()
        };
        lane.change_owner(b, &project);
        assert_eq!(lane.track, Some(b));
        assert!(lane.draft.is_none());
    }

    #[test]
    fn presentation_distinguishes_local_drafts_canonical_pending_and_exact_applied_revision() {
        assert_eq!(
            presentation(None, true, true, 7, Some(7)),
            "draft · not applied"
        );
        assert!(
            presentation(None, false, true, 7, Some(6)).contains("canonical revision unchanged")
        );
        assert!(presentation(None, false, false, 7, Some(6)).contains("application pending"));
        assert!(
            presentation(None, false, false, 7, Some(7)).contains("curve is a prepared preview")
        );
        assert_eq!(
            presentation(Some("occupied beat"), true, false, 7, None),
            "occupied beat"
        );
    }
}

#[cfg(feature = "ui-test-support")]
pub(in crate::editor) mod native {
    use super::*;
    use gpui::{
        Modifiers, MouseButton, TestAppContext, VisualTestContext, point as gpui_point, px, size,
    };
    use std::sync::Arc;
    pub(in crate::editor) fn window(
        cx: &mut TestAppContext,
    ) -> (gpui::AnyWindowHandle, Entity<EditorView>, TrackId) {
        cx.update(super::super::super::bind_editor_keys);
        let (project, track, _) = project();
        let preview = Arc::new(hex_engine::GainAutomationPreview::prepare(&project).unwrap());
        let (handle, entity) =
            super::super::super::clip_drag_ui_test::editor_window(cx, project, Arc::default());
        entity.update(cx, |view, cx| {
            let old = view.state.as_ref().unwrap();
            view.state = Some(Arc::new(ViewState {
                canonical_audio_source: None,
                comparison_audio: None,
                project: old.project.clone(),
                waveforms: old.waveforms.clone(),
                source_overviews: old.source_overviews.clone(),
                audio_clip_waveforms: old.audio_clip_waveforms.clone(),
                midi_preview: old.midi_preview.clone(),
                gain_preview: Ok(preview),
                timeline_frames: old.timeline_frames,
                can_undo: true,
                can_redo: false,
                revision: 1,
                unsaved: true,
                document_path: None,
            }));
            view.audio_detail.clip_view_open = false;
            view.tracks.gain_lane.track = Some(track);
            view.tracks.gain_lane.selected = Some(BeatTime::from_raw(2));
            cx.notify();
        });
        (handle, entity, track)
    }
    #[gpui::test]
    fn status_bar_sets_selected_gain_points_in_db_and_retains_preview(cx: &mut TestAppContext) {
        let (handle, entity, track) = window(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        entity.update(&mut visual, |view, cx| {
            view.tracks
                .gain_lane
                .set_selection(vec![BeatTime::from_raw(1), BeatTime::from_raw(2)], None);
            view.settings.playback.preferences.start_playback_on_record = false;
            cx.notify();
        });
        visual.run_until_parked();
        let field = visual.debug_bounds("automation-status-value").unwrap();
        visual.simulate_click(field.center(), Modifiers::default());
        visual.simulate_keystrokes("- ` 6 enter");
        visual.run_until_parked();
        entity.read_with(&visual, |view, _| {
            assert!(view.recording.mode.normal_record_enabled());
            let points = view.tracks.gain_lane.display_group_points(track).unwrap();
            assert!((points[0].gain - 10_f32.powf(-6. / 20.)).abs() < 1e-6);
            assert_eq!(points[0].gain, points[1].gain);
            assert_eq!(points[2].gain, 0.);
            assert_eq!(view.worker_requests_pending, 1);
        });
    }

    #[gpui::test]
    fn source_rebind_is_refused_while_gain_draft_is_owned(cx: &mut TestAppContext) {
        let (_handle, entity, track) = window(cx);
        let mut model = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        let Created::NativeSource(source) = model
            .execute(Command::from(
                hex_project::DeviceCommand::CreateNativeSource {
                    name: "source".into(),
                    devices: vec![hex_project::default_instrument_state().unwrap()],
                    instrument_index: 0,
                },
            ))
            .unwrap()
        else {
            panic!("source")
        };
        entity.update(cx, |view, _| {
            view.tracks.gain_lane.draft = Some(Draft {
                generation: 0,
                revision: 1,
                track,
                from: None,
                point: point(2, 0.75),
                pointer: None,
                snap: None,
                snap_release_pos: None,
            });
            let request = Request::RebindNativeSource {
                project_generation: 0,
                revision: 1,
                track,
                expected_source: None,
                source: None,
            };
            assert!(!view.admit_independent_edit_with_local_draft(&request));
            assert!(!view.admit_independent_edit_with_local_draft(
                &Request::ChooseNativeSourceReceiver {
                    project_generation: 0,
                    revision: 1,
                    source,
                    expected_receiver: None,
                    track,
                }
            ));
            assert!(!view.admit_independent_edit_with_local_draft(
                &Request::DeleteRetainedSource {
                    project_generation: 0,
                    revision: 1,
                    source,
                }
            ));
            assert!(!view.admit_independent_edit_with_local_draft(
                &Request::CreateRetainedNativeSource {
                    project_generation: 0,
                    revision: 1,
                    type_id: Box::new(hex_project::default_instrument_state().unwrap().type_id()),
                    name: "source".into(),
                }
            ));
            assert!(!view.admit_independent_edit_with_local_draft(
                &Request::RenameRetainedSource {
                    project_generation: 0,
                    revision: 1,
                    source,
                    name: "renamed".into(),
                }
            ));
            assert!(view.tracks.gain_lane.draft.is_some());
            assert!(
                view.error
                    .as_deref()
                    .is_some_and(|error| error.contains("gain point gesture"))
            );
        });
    }
    #[gpui::test]
    fn pane_preserves_fixed_rows_and_right_header_alignment_at_minimum_size(
        cx: &mut TestAppContext,
    ) {
        let (handle, entity, _) = window(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(880.0), px(540.0)));
        visual.run_until_parked();
        let lane = visual.debug_bounds("gain-lane").unwrap();
        let plot = visual.debug_bounds("gain-lane-plot").unwrap();
        let header = visual.debug_bounds("main-track-header").unwrap();
        assert_eq!(lane.size.height, px(96.0));
        assert_eq!(plot.origin.x + plot.size.width, header.origin.x);
        assert!(
            visual
                .debug_bounds("arrangement-content")
                .unwrap()
                .size
                .height
                > px(1.0)
        );
        entity.update(&mut visual, |view, cx| {
            view.cycle_gain_point(false, cx);
            assert_eq!(view.tracks.gain_lane.selected, Some(BeatTime::from_raw(1)));
            view.cycle_gain_point(true, cx);
            assert_eq!(view.tracks.gain_lane.selected, Some(BeatTime::from_raw(2)));
        });
    }
    #[gpui::test]
    fn click_on_coincident_authored_point_keeps_exact_beat_and_drag_is_local_until_release(
        cx: &mut TestAppContext,
    ) {
        let (handle, entity, _) = window(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();
        let bounds = visual.debug_bounds("gain-lane-plot").unwrap();
        let position = gpui_point(
            bounds.origin.x,
            bounds.origin.y + bounds.size.height * (1.0 - gain_display_position(1.5)),
        );
        visual.simulate_mouse_down(position, MouseButton::Left, Modifiers::default());
        entity.update(&mut visual, |view, _| {
            let draft = view.tracks.gain_lane.draft.unwrap();
            assert_eq!(draft.point.beat, BeatTime::from_raw(2));
            assert_eq!(view.state.as_ref().unwrap().revision, 1);
            assert!(view.pending_requests.is_empty());
        });
        visual.simulate_mouse_move(
            position + gpui_point(px(20.0), px(8.0)),
            Some(MouseButton::Left),
            Modifiers::default(),
        );
        entity.update(&mut visual, |view, cx| {
            assert!(view.tracks.gain_lane.draft.is_some());
            assert_eq!(view.state.as_ref().unwrap().revision, 1);
            assert!(view.cancel_gain_draft(cx));
            assert!(!view.cancel_gain_draft(cx));
        });
    }
    #[gpui::test]
    fn invalid_numeric_draft_refuses_actions_and_undo_cancels_before_history(
        cx: &mut TestAppContext,
    ) {
        let (handle, entity, _) = window(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();
        let bounds = visual.debug_bounds("gain-point-value-value").unwrap();
        visual.simulate_mouse_down(bounds.center(), MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_up(bounds.center(), MouseButton::Left, Modifiers::default());
        visual.simulate_keystrokes("cmd-a");
        visual.simulate_input("nan");
        visual.simulate_keystrokes("enter");
        visual.run_until_parked();
        entity.update(&mut visual, |view, cx| {
            assert!(
                view.tracks
                    .gain_lane
                    .gain
                    .as_ref()
                    .unwrap()
                    .entity
                    .read(cx)
                    .is_editing()
            );
            view.gain_edit(GainLaneEdit::Clear, cx);
            assert!(
                view.tracks
                    .gain_lane
                    .error
                    .as_ref()
                    .unwrap()
                    .contains("local draft")
            );
            assert_eq!(view.worker_requests_pending, 0);
        });
        visual.simulate_keystrokes("cmd-z");
        visual.run_until_parked();
        entity.update(&mut visual, |view, cx| {
            assert!(view.tracks.gain_lane.draft.is_none());
            assert!(
                !view
                    .tracks
                    .gain_lane
                    .gain
                    .as_ref()
                    .is_some_and(|binding| binding.entity.read(cx).is_editing())
            );
            assert_eq!(view.worker_requests_pending, 0);
        });
    }

    #[gpui::test]
    fn t_and_command_r_preserve_active_gain_numeric_draft(cx: &mut TestAppContext) {
        let (handle, entity, _) = window(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();
        let bounds = visual.debug_bounds("gain-point-value-value").unwrap();
        visual.simulate_mouse_down(bounds.center(), MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_up(bounds.center(), MouseButton::Left, Modifiers::default());
        visual.simulate_keystrokes("cmd-a");
        visual.simulate_input("invalid");
        visual.run_until_parked();
        let focus = visual.update(|window, cx| window.focused(cx).unwrap());
        for key in ["t", "cmd-r"] {
            visual.simulate_keystrokes(key);
            visual.update(|window, _| assert!(focus.is_focused(window)));
            entity.update(&mut visual, |view, cx| {
                assert!(view.gain_numeric_editing(cx));
                assert!(!view.tracks.name.is_editing());
                assert!(view.interaction.clip_name_edit.is_none());
                assert!(view.test_probes.last_enqueued_edit.is_none());
                assert_eq!(view.worker_requests_pending, 0);
            });
        }
    }

    #[gpui::test]
    fn command_f_cancels_invalid_gain_draft_and_focuses_search(cx: &mut TestAppContext) {
        let (handle, entity, _) = window(cx);
        let visual = &mut VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();
        let bounds = visual.debug_bounds("gain-point-value-value").unwrap();
        visual.simulate_mouse_down(bounds.center(), MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_up(bounds.center(), MouseButton::Left, Modifiers::default());
        visual.simulate_keystrokes("cmd-a");
        visual.simulate_input("invalid");
        visual.simulate_keystrokes("enter");
        visual.run_until_parked();
        visual.simulate_keystrokes("cmd-f");
        visual.run_until_parked();
        entity.update(visual, |view, cx| {
            assert!(!view.gain_numeric_editing(cx));
            assert_eq!(view.worker_requests_pending, 0);
            assert!(view.browser.open);
        });
        visual.simulate_input("mix");
        visual.simulate_keystrokes("down escape");
        entity.read_with(visual, |view, cx| {
            assert!(
                view.browser.search.read(cx).text().is_empty(),
                "browser escape must resolve after cmd-f cancels invalid gain edit"
            )
        });
    }

    #[gpui::test]
    fn escape_cancels_invalid_numeric_text_without_an_edit(cx: &mut TestAppContext) {
        let (handle, entity, _) = window(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();
        let bounds = visual.debug_bounds("gain-point-value-value").unwrap();
        visual.simulate_mouse_down(bounds.center(), MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_up(bounds.center(), MouseButton::Left, Modifiers::default());
        visual.simulate_keystrokes("cmd-a");
        visual.simulate_input("invalid");
        visual.run_until_parked();
        visual.simulate_keystrokes("enter");
        visual.run_until_parked();
        entity.update(&mut visual, |view, cx| {
            assert!(view.gain_numeric_editing(cx));
            assert_eq!(view.worker_requests_pending, 0);
        });
        visual.simulate_keystrokes("escape");
        visual.run_until_parked();
        entity.update(&mut visual, |view, cx| {
            assert!(view.tracks.gain_lane.draft.is_none());
            assert!(
                !view
                    .tracks
                    .gain_lane
                    .gain
                    .as_ref()
                    .is_some_and(|binding| binding.entity.read(cx).is_editing())
            );
            assert_eq!(view.worker_requests_pending, 0);
            assert_eq!(view.gain_point().unwrap().beat.raw(), 2);
        });
    }
    #[gpui::test]
    fn pointer_release_submits_once_and_shared_viewport_survives_zoom(cx: &mut TestAppContext) {
        let (handle, entity, _) = window(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        entity.update(&mut visual, |view, cx| {
            view.viewport = Some(Viewport {
                start: 24000,
                length: 48000,
            });
            cx.notify();
        });
        visual.run_until_parked();
        let bounds = visual.debug_bounds("gain-lane-plot").unwrap();
        let p = bounds.center();
        visual.simulate_mouse_down(p, MouseButton::Left, Modifiers::default());
        entity.update(&mut visual, |view, _| {
            assert_eq!(
                view.tracks.gain_lane.draft.unwrap().point.beat,
                BeatTime::from_quarters(2).unwrap()
            );
            assert_eq!(view.worker_requests_pending, 0);
        });
        visual.simulate_mouse_up(p, MouseButton::Left, Modifiers::default());
        entity.update(&mut visual, |view, _| {
            assert!(view.tracks.gain_lane.draft.is_none());
            assert_eq!(view.worker_requests_pending, 1);
        });
        visual.simulate_mouse_up(p, MouseButton::Left, Modifiers::default());
        entity.update(&mut visual, |view, _| {
            assert_eq!(view.worker_requests_pending, 1);
        });
    }

    #[gpui::test]
    fn unrelated_edit_refuses_during_gain_gesture_but_release_commits(cx: &mut TestAppContext) {
        let (handle, entity, track) = window(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();
        let position = visual.debug_bounds("gain-lane-plot").unwrap().center();
        visual.simulate_mouse_down(position, MouseButton::Left, Modifiers::default());
        entity.update(&mut visual, |view, _| {
            assert!(view.tracks.gain_lane.draft.is_some());
            assert!(!view.enqueue(hex_session::service::Request::Edit(
                hex_project::Command::from(hex_project::TrackCommand::Mute { track, muted: true })
            )));
            assert!(view.tracks.gain_lane.draft.is_some());
            assert_eq!(view.worker_requests_pending, 0);
            assert!(
                view.error
                    .as_deref()
                    .unwrap()
                    .contains("gain point gesture")
            );
        });
        visual.simulate_mouse_up(position, MouseButton::Left, Modifiers::default());
        entity.update(&mut visual, |view, _| {
            assert!(view.tracks.gain_lane.draft.is_none());
            assert_eq!(view.worker_requests_pending, 1);
            assert!(view.tracks.gain_lane.pending.is_some());
        });
    }

    #[gpui::test]
    fn unrelated_edit_preserves_numeric_gain_text_and_valid_commit(cx: &mut TestAppContext) {
        cx.update(super::super::super::bind_editor_keys);
        let mut expected = vec![
            point(1, 0.5),
            point(2, 1.5),
            point(BeatTime::ONE.raw(), 0.0),
        ];
        let mut fixture = super::super::super::worker_ui_fixture::open(
            cx,
            vec![Command::from(hex_project::TrackCommand::AddTrack {
                name: "first".into(),
            })],
        );
        let entity = fixture.editor.clone();
        let track = entity.update(cx, |view, _| {
            let track = view
                .state
                .as_ref()
                .unwrap()
                .project
                .tracks()
                .last()
                .unwrap()
                .id();
            assert!(
                view.enqueue(hex_session::service::Request::Edit(Command::from(
                    hex_project::AutomationCommand::ReplaceTrackGainEnvelope {
                        track,
                        points: expected.clone()
                    }
                )))
            );
            track
        });
        let mut visual = VisualTestContext::from_window(fixture.handle, cx);
        let mut settle = |visual: &mut VisualTestContext| {
            let deadline = crate::test_wait::hang_deadline();
            loop {
                fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
                if entity.update(visual, |view, cx| {
                    view.tick(cx);
                    view.worker_requests_pending == 0
                        && !view.device_gesture_pending()
                        && view.tracks.gain_lane.pending.is_none()
                }) {
                    break;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "editor did not settle"
                );
                std::thread::yield_now();
            }
        };
        settle(&mut visual);
        entity.update(&mut visual, |view, cx| {
            view.audio_detail.clip_view_open = false;
            view.tracks.gain_lane.track = Some(track);
            view.tracks.gain_lane.selected = Some(BeatTime::from_raw(2));
            cx.notify();
        });
        visual.run_until_parked();
        let position = visual
            .debug_bounds("gain-point-value-value")
            .unwrap()
            .center();
        visual.simulate_click(position, Modifiers::default());
        visual.simulate_keystrokes("cmd-a");
        visual.simulate_input("invalid");
        entity.update(&mut visual, |view, cx| {
            assert!(view.gain_numeric_editing(cx));
            assert!(!view.enqueue(hex_session::service::Request::Edit(
                hex_project::Command::from(hex_project::TrackCommand::Mute { track, muted: true })
            )));
            assert!(view.gain_numeric_editing(cx));
            let generation = view.project_generation;
            let revision = view.state.as_ref().unwrap().revision;
            assert!(
                !view.enqueue(hex_session::service::Request::DeviceAutomationControl {
                    project_generation: generation,
                    revision,
                    edit: hex_session::service::DeviceAutomationControlEdit::Reenable,
                })
            );
            use hex_session::service::{Request, TruncatedImportRecovery};
            use hex_session::tuning_gesture::TuningLibraryOperation;
            let requests = [
                Request::RecoverTruncatedImport(
                    TruncatedImportRecovery::new(Request::Import("fixture.wav".into())).unwrap(),
                ),
                Request::ReorderTracks {
                    project_generation: generation,
                    revision,
                    tracks: hex_project::TrackSelectionIds::new(&[track]).unwrap(),
                    before: None,
                },
                Request::AddNativeDevice {
                    track,
                    class: hex_engine::NativeDeviceClass::Effect,
                    type_id: Box::new(
                        hex_lattice_contract::DeviceTypeId::new("hex.utility").unwrap(),
                    ),
                    before: None,
                },
                Request::BounceArrangement {
                    project_generation: generation,
                    revision,
                    target: hex_project::BounceTarget::Track(track),
                    in_place: true,
                    adoption: hex_project::BounceAdoption::NewTracks,
                    control: hex_session::service::ExportControl::default(),
                },
                Request::TuningLibrary {
                    project_generation: generation,
                    revision,
                    operation_id: 1,
                    operation: TuningLibraryOperation::Load { slot: 0 },
                },
                Request::Undo,
                Request::Redo,
            ];
            for request in requests {
                let request_name = std::mem::discriminant(&request);
                assert!(!view.enqueue(request), "admitted {request_name:?}");
                assert_eq!(
                    view.error.as_deref(),
                    Some("finish or cancel the numeric draft before editing")
                );
            }
            assert_eq!(
                view.worker_requests_pending, 0,
                "invalid draft must reject independent edits"
            );
            view.begin_device_gesture(
                hex_session::device_gesture::GestureTarget::TrackGain { track },
                hex_lattice_contract::ParameterValue::Float(1.0),
            )
            .unwrap();
            assert!(!view.enqueue_device_barrier(Request::Undo));
            assert!(view.device_panel.gesture_barriers.is_empty());
            assert!(!view.device_panel.gesture.has_pending_terminal());
            assert_eq!(
                view.worker_requests_pending, 1,
                "only the gesture Begin was admitted"
            );
            assert_eq!(
                view.tracks
                    .gain_lane
                    .gain
                    .as_ref()
                    .unwrap()
                    .entity
                    .read(cx)
                    .display_text(),
                "invalid"
            );
            view.cancel_device_gesture().unwrap();
        });
        settle(&mut visual);
        visual.simulate_keystrokes("cmd-a");
        visual.simulate_input("75");
        visual.simulate_keystrokes("enter");
        visual.run_until_parked();
        entity.update(&mut visual, |view, cx| {
            assert!(!view.gain_numeric_editing(cx));
            assert_eq!(view.worker_requests_pending, 1);
            assert!(view.tracks.gain_lane.pending.is_some());
        });
        expected[1].gain = 0.75;
        settle(&mut visual);
        entity.read_with(&visual, |view, _| {
            assert_eq!(
                view.state
                    .as_ref()
                    .unwrap()
                    .project
                    .track(track)
                    .unwrap()
                    .gain_envelope(),
                expected
            );
        });
        fixture.finish(cx);
    }
    #[gpui::test]
    fn header_automation_toggles_the_arrangement_without_opening_a_gain_editor(
        cx: &mut TestAppContext,
    ) {
        let (handle, entity, track) = window(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(880.0), px(540.0)));
        entity.update(&mut visual, |view, cx| {
            view.tracks.gain_lane.track = None;
            view.audio_detail.clip_view_open = true;
            cx.notify();
        });
        visual.run_until_parked();
        let selector =
            Box::leak(format!("track-automation-toggle-{}", track.value()).into_boxed_str());
        for enabled in [true, false] {
            let button = visual.debug_bounds(selector).unwrap().center();
            visual.simulate_click(button, Modifiers::default());
            visual.run_until_parked();
            entity.read_with(&visual, |view, _| {
                assert_eq!(view.tracks.automation_view.enabled, enabled);
                assert!(view.tracks.gain_lane.track.is_none());
                assert!(view.audio_detail.clip_view_open);
                assert_eq!(view.state.as_ref().unwrap().revision, 1);
            });
            assert!(visual.debug_bounds("gain-lane").is_none());
            assert!(
                visual
                    .debug_bounds("arrangement-content")
                    .unwrap()
                    .size
                    .height
                    > px(1.0)
            );
        }
    }
    #[gpui::test]
    fn reopening_details_closes_local_lane_without_consuming_history(cx: &mut TestAppContext) {
        let (handle, entity, _) = window(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();
        entity.update(&mut visual, |view, cx| {
            let p = view.gain_point().unwrap();
            assert!(view.begin_gain_draft(Some(p.beat), p));
            view.audio_detail.clip_view_open = true;
            cx.notify();
        });
        visual.run_until_parked();
        assert!(visual.debug_bounds("gain-lane").is_none());
        entity.update(&mut visual, |view, _| {
            assert!(view.tracks.gain_lane.draft.is_none());
            assert_eq!(view.worker_requests_pending, 0);
            assert_eq!(view.state.as_ref().unwrap().revision, 1);
        });
    }
    #[gpui::test]
    fn numeric_gain_commit_retains_exact_authored_beat_and_is_a_single_request(
        cx: &mut TestAppContext,
    ) {
        let (handle, entity, _) = window(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();
        let bounds = visual.debug_bounds("gain-point-value-value").unwrap();
        visual.simulate_mouse_down(bounds.center(), MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_up(bounds.center(), MouseButton::Left, Modifiers::default());
        visual.simulate_keystrokes("cmd-a");
        visual.simulate_input("125%");
        visual.simulate_keystrokes("a");
        visual.run_until_parked();
        entity.update(&mut visual, |view, cx| {
            assert!(!view.tracks.automation_view.enabled);
            assert!(view.gain_numeric_editing(cx));
            assert_eq!(view.worker_requests_pending, 0);
            assert_eq!(view.tracks.gain_lane.selected, Some(BeatTime::from_raw(2)));
        });
        // The text editor owns the typed a; replace that invalid numeric text.
        visual.simulate_keystrokes("cmd-a");
        visual.simulate_input("125%");
        visual.simulate_keystrokes("enter");
        visual.run_until_parked();
        entity.update(&mut visual, |view, _| {
            assert_eq!(view.worker_requests_pending, 1);
            assert_eq!(view.tracks.gain_lane.selected, Some(BeatTime::from_raw(2)));
            assert!(view.tracks.gain_lane.draft.is_none());
        });
    }
    #[gpui::test]
    fn occupied_pointer_move_refuses_before_actor_and_keeps_visible_draft(cx: &mut TestAppContext) {
        let (handle, entity, _) = window(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();
        let bounds = visual.debug_bounds("gain-lane-plot").unwrap();
        let start = gpui_point(
            bounds.origin.x,
            bounds.origin.y + bounds.size.height * (1.0 - gain_display_position(1.5)),
        );
        let to = gpui_point(
            bounds.origin.x + bounds.size.width * (24000.0 / 384000.0),
            start.y,
        );
        visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(to, Some(MouseButton::Left), Modifiers::default());
        visual.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
        entity.update(&mut visual, |view, cx| {
            assert_eq!(view.worker_requests_pending, 0);
            assert!(view.tracks.gain_lane.draft.is_some());
            assert!(
                view.tracks
                    .gain_lane
                    .error
                    .as_ref()
                    .unwrap()
                    .contains("occupied")
            );
            assert_eq!(view.gain_point().unwrap().beat.raw(), 2);
            assert!(view.cancel_gain_draft(cx));
        });
    }
    #[gpui::test]
    fn authored_points_beyond_content_remain_visible_without_extending_export_extent(
        cx: &mut TestAppContext,
    ) {
        let (handle, entity, track) = window(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        entity.update(&mut visual, |view, cx| {
            // This test exercises auto-fit before a canonical lane install.
            view.viewport = None;
            let old = view.state.as_ref().unwrap();
            let mut project = Editor::new((*old.project).clone(), 8).unwrap();
            project
                .execute(Command::from(
                    hex_project::AutomationCommand::UpsertTrackGainPoint {
                        track,
                        point: point(100 * BeatTime::ONE.raw(), 0.5),
                    },
                ))
                .unwrap();
            let project = Arc::new(project.project().clone());
            let preview = hex_engine::GainAutomationPreview::prepare(&project).unwrap();
            let content_extent = old.timeline_frames;
            view.state = Some(Arc::new(ViewState {
                canonical_audio_source: None,
                comparison_audio: None,
                project: project.clone(),
                gain_preview: Ok(Arc::new(preview)),
                waveforms: old.waveforms.clone(),
                source_overviews: old.source_overviews.clone(),
                audio_clip_waveforms: old.audio_clip_waveforms.clone(),
                midi_preview: old.midi_preview.clone(),
                timeline_frames: content_extent,
                revision: 2,
                can_undo: true,
                can_redo: false,
                unsaved: true,
                document_path: None,
            }));
            assert!(
                view.visible_viewport(content_extent)
                    .fraction(2400000)
                    .is_some()
            );
            assert_eq!(view.state.as_ref().unwrap().timeline_frames, content_extent);
            view.tracks.gain_lane.track = None;
            assert!(
                view.visible_viewport(content_extent)
                    .fraction(2400000)
                    .is_none()
            );
            cx.notify();
        });
    }
    #[gpui::test]
    fn touch_only_lane_preview_ownership_and_display_extent_are_truthful(cx: &mut TestAppContext) {
        let (handle, entity, track) = window(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        entity.update(&mut visual, |view, cx| {
            // This test exercises auto-fit before a canonical lane install.
            view.viewport = None;
            let old = view.state.as_ref().unwrap();
            let mut snapshot = old.project.snapshot();
            let owner = snapshot
                .tracks
                .iter_mut()
                .find(|owner| owner.id == track.value())
                .unwrap();
            owner.gain_envelope.clear();
            owner.gain = 0.25;
            owner.gain_touch_epoch = 1;
            owner.gain_touch_spans = vec![hex_project::GainTouchSpan {
                source_start: BeatTime::ONE,
                start: BeatTime::ONE,
                end: BeatTime::from_quarters(100).unwrap(),
                context: hex_project::GainTouchContext {
                    recording_epoch: 1,
                    project_generation: 0,
                    canonical_revision: 1,
                    audio_revision: 1,
                    transport_epoch: 1,
                    gesture_epoch: 1,
                    gesture_serial: 1,
                    sample_rate: 48000,
                    loop_pass: 0,
                },
                steps: vec![hex_project::GainTouchStep {
                    beat: BeatTime::ONE,
                    gain: 0.8,
                    origin_beat: BeatTime::ONE,
                    source_sequence: 1,
                }],
            }];
            let project = Arc::new(Project::from_snapshot(snapshot).unwrap());
            let preview = Arc::new(hex_engine::GainAutomationPreview::prepare(&project).unwrap());
            let content_extent = old.timeline_frames;
            view.state = Some(Arc::new(ViewState {
                canonical_audio_source: None,
                comparison_audio: None,
                project,
                gain_preview: Ok(preview),
                waveforms: old.waveforms.clone(),
                source_overviews: old.source_overviews.clone(),
                audio_clip_waveforms: old.audio_clip_waveforms.clone(),
                midi_preview: old.midi_preview.clone(),
                timeline_frames: old.timeline_frames,
                can_undo: old.can_undo,
                can_redo: old.can_redo,
                revision: old.revision,
                unsaved: old.unsaved,
                document_path: old.document_path.clone(),
            }));
            let state = view.state.as_ref().unwrap();
            assert_eq!(preview_gain(state, track, 0), Some(0.25));
            // Read-only paint follows playback's 5 ms Touch and rejoin ramps.
            // Authored targets remain unchanged, but their first frame is no
            // longer an instantaneous jump to the final gain.
            let first = preview_gain(state, track, 24000).unwrap();
            let middle = preview_gain(state, track, 24119).unwrap();
            assert!(0.25 < first && first < middle && middle < 0.8);
            assert_eq!(preview_gain(state, track, 24239), Some(0.8));
            let released = preview_gain(state, track, 2400000).unwrap();
            assert!(0.25 < released && released < 0.8);
            assert_eq!(preview_gain(state, track, 2400239), Some(0.25));
            assert!(
                view.visible_viewport(content_extent)
                    .fraction(2400000)
                    .is_some()
            );
            assert_eq!(state.timeline_frames, content_extent);
            assert!(!view.begin_gain_draft(None, point(0, 0.5)));
            assert!(
                view.tracks
                    .gain_lane
                    .error
                    .as_ref()
                    .unwrap()
                    .contains("read-only")
            );
            assert!(
                view.gain_action_admitted(cx),
                "clear remains an available recovery action"
            );
            cx.notify();
        });
    }

    #[gpui::test]
    fn automation_mode_volume_touch_selects_gain_lane_and_tracks_live_dotted_line_through_delayed_ack(
        cx: &mut TestAppContext,
    ) {
        use hex_lattice_contract::{NativeDeviceMetadata, ParameterValue};
        use hex_project::{Command, Created, DeviceAutomationTarget, Editor, Project};
        use hex_session::device_gesture::{GestureAck, GesturePhase, GestureTarget};
        use std::sync::Arc;

        let mut editor_model = Editor::new(Project::new(48_000).unwrap(), 4).unwrap();
        let Created::Track(track_a) = editor_model
            .execute(Command::from(hex_project::TrackCommand::AddTrack {
                name: "lead".into(),
            }))
            .unwrap()
        else {
            panic!("track a")
        };
        let Created::Track(track_b) = editor_model
            .execute(Command::from(hex_project::TrackCommand::AddTrack {
                name: "bass".into(),
            }))
            .unwrap()
        else {
            panic!("track b")
        };
        let utility_state = hex_devices::utility::UTILITY_DEFINITION
            .default_state()
            .unwrap();
        let Created::Device(dev_a) = editor_model
            .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track: track_a,
                before: None,
                state: utility_state.clone(),
            }))
            .unwrap()
        else {
            panic!("device a")
        };
        let Created::Device(dev_b) = editor_model
            .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track: track_b,
                before: None,
                state: utility_state,
            }))
            .unwrap()
        else {
            panic!("device b")
        };

        let (handle, entity) = crate::editor::clip_drag_ui_test::editor_window(
            cx,
            editor_model.project().clone(),
            Arc::default(),
        );
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(880.0), px(540.0)));

        // Enable automation mode and place a device main lane on both tracks.
        let owner_a = crate::editor::device_panel::DevicePanelOwner::Track(track_a);
        let owner_b = crate::editor::device_panel::DevicePanelOwner::Track(track_b);
        entity.update(&mut visual, |view, cx| {
            view.toggle_automation_view(cx);
            assert!(view.tracks.automation_view.enabled);
            view.device_panel.owner = Some(owner_a);
            assert!(
                view.remember_automation_parameter(dev_a, DeviceAutomationTarget::HostOutputGain)
            );
            view.device_panel.owner = Some(owner_b);
            assert!(
                view.remember_automation_parameter(dev_b, DeviceAutomationTarget::HostOutputGain)
            );
            assert!(view.tracks.automation_view.devices.has_main(owner_a));
            assert!(view.tracks.automation_view.devices.has_main(owner_b));
            cx.notify();
        });
        visual.run_until_parked();

        let dotted_selector =
            Box::leak(format!("gain-dotted-{}-true", track_a.value()).into_boxed_str());
        assert!(
            visual.debug_bounds(dotted_selector).is_none(),
            "device main lane owns track A before touching mixer volume"
        );

        // Touch track A's mixer volume (Begin): replaces track A's device main lane
        // with its gain lane while keeping track B's device main lane intact.
        let begin_key = entity.update(&mut visual, |view, cx| {
            view.begin_device_gesture(
                GestureTarget::TrackGain { track: track_a },
                ParameterValue::Float(1.0),
            )
            .unwrap();
            assert_eq!(view.tracks.gain_lane.track, Some(track_a));
            assert!(!view.tracks.automation_view.devices.has_main(owner_a));
            assert!(view.tracks.automation_view.devices.has_main(owner_b));
            let key = view.device_panel.gesture.snapshot().unwrap().key;
            cx.notify();
            key
        });
        visual.run_until_parked();
        let y_at_unity = visual
            .debug_bounds(dotted_selector)
            .expect("inline dotted gain line visible after mixer volume touch")
            .origin
            .y;

        // Acknowledge Begin and drag volume down to 0.25: dotted line tracks frame by frame.
        let change_seq = entity.update(&mut visual, |view, cx| {
            assert!(view.acknowledge_device_gesture(&GestureAck {
                key: begin_key,
                phase: GesturePhase::Begin,
                sequence: 0,
                accepted: true,
                preview_retained: false,
                source_lost: false,
                reason: None,
            }));
            view.change_device_gesture(ParameterValue::Float(0.25))
                .unwrap();
            let seq = view.device_panel.gesture.snapshot().unwrap().sequence;
            cx.notify();
            seq
        });
        visual.run_until_parked();
        let y_at_quarter = visual
            .debug_bounds(dotted_selector)
            .expect("dotted line at 0.25 preview")
            .origin
            .y;
        assert!(
            y_at_quarter > y_at_unity + px(4.0),
            "lower gain must move dotted line downward ({y_at_unity:?} -> {y_at_quarter:?})"
        );

        // Acknowledge Change and release (Commit) to 0.125 WITHOUT worker Commit ACK yet:
        // completed repaints must hold the released preview height and never snap back to 1.0.
        let commit_seq = entity.update(&mut visual, |view, cx| {
            assert!(view.acknowledge_device_gesture(&GestureAck {
                key: begin_key,
                phase: GesturePhase::Change,
                sequence: change_seq,
                accepted: true,
                preview_retained: false,
                source_lost: false,
                reason: None,
            }));
            view.finish_device_gesture(ParameterValue::Float(0.125))
                .unwrap();
            let seq = view.device_panel.gesture.snapshot().unwrap().sequence;
            cx.notify();
            seq
        });
        for _ in 0..3 {
            visual.update(|window, cx| {
                window.refresh();
                window.draw(cx).clear();
            });
            let y_pending = visual
                .debug_bounds(dotted_selector)
                .expect("dotted line retained through delayed ACK repaint")
                .origin
                .y;
            assert!(
                y_pending > y_at_quarter + px(1.0),
                "released preview must stay at 0.125 across delayed-ACK repaints ({y_pending:?} vs {y_at_quarter:?})"
            );
        }

        // Install canonical 0.125 alongside exact terminal Commit ACK: dotted line stays seamless.
        editor_model
            .execute(Command::from(hex_project::TrackCommand::Gain {
                track: track_a,
                gain: 0.125,
            }))
            .unwrap();
        let committed_project = Arc::new(editor_model.project().clone());
        let committed_preview =
            Arc::new(hex_engine::GainAutomationPreview::prepare(&committed_project).unwrap());
        let y_before_ack = visual
            .debug_bounds(dotted_selector)
            .expect("pre-ack dotted y")
            .origin
            .y;
        entity.update(&mut visual, |view, cx| {
            let old = view.state.as_ref().unwrap().clone();
            view.state = Some(Arc::new(ViewState {
                canonical_audio_source: old.canonical_audio_source.clone(),
                comparison_audio: old.comparison_audio.clone(),
                project: committed_project,
                gain_preview: Ok(committed_preview),
                waveforms: old.waveforms.clone(),
                source_overviews: old.source_overviews.clone(),
                audio_clip_waveforms: old.audio_clip_waveforms.clone(),
                midi_preview: old.midi_preview.clone(),
                timeline_frames: old.timeline_frames,
                can_undo: true,
                can_redo: false,
                revision: old.revision + 1,
                unsaved: true,
                document_path: old.document_path.clone(),
            }));
            assert!(view.acknowledge_device_gesture(&GestureAck {
                key: begin_key,
                phase: GesturePhase::Commit,
                sequence: commit_seq,
                accepted: true,
                preview_retained: false,
                source_lost: false,
                reason: None,
            }));
            cx.notify();
        });
        visual.run_until_parked();
        let y_after_ack = visual
            .debug_bounds(dotted_selector)
            .expect("post-ack dotted y")
            .origin
            .y;
        assert_eq!(
            y_after_ack, y_before_ack,
            "dotted line must remain seamless when terminal ACK installs canonical gain"
        );
    }

    #[gpui::test]
    fn marquee_select_shift_add_cmd_toggle_and_group_move_commit_in_one_undo(
        cx: &mut TestAppContext,
    ) {
        use hex_project::{Command, Created, Editor, GainInterpolation, GainPoint, Project};
        use hex_session::service::{GainLaneEdit, Request};
        use std::sync::Arc;

        let p0 = GainPoint {
            incoming_gain: None,
            beat: BeatTime::from_quarters(1).unwrap(),
            gain: 0.5,
            outgoing: GainInterpolation::Linear,
        };
        let p1 = GainPoint {
            incoming_gain: None,
            beat: BeatTime::from_quarters(2).unwrap(),
            gain: 1.0,
            outgoing: GainInterpolation::Linear,
        };
        let p2 = GainPoint {
            incoming_gain: None,
            beat: BeatTime::from_quarters(4).unwrap(),
            gain: 1.5,
            outgoing: GainInterpolation::Linear,
        };
        let mut model = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        let Created::Track(track) = model
            .execute(Command::from(hex_project::TrackCommand::AddTrack {
                name: "g".into(),
            }))
            .unwrap()
        else {
            panic!("track")
        };
        model
            .execute(Command::from(
                hex_project::AutomationCommand::ReplaceTrackGainEnvelope {
                    track,
                    points: vec![p0, p1, p2],
                },
            ))
            .unwrap();
        let initial_envelope = model
            .project()
            .track(track)
            .unwrap()
            .gain_envelope()
            .to_vec();

        let (handle, entity) = crate::editor::clip_drag_ui_test::editor_window(
            cx,
            model.project().clone(),
            Arc::default(),
        );
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(880.0), px(540.0)));
        entity.update(&mut visual, |view, cx| {
            view.audio_detail.clip_view_open = false;
            view.tracks.gain_lane.track = Some(track);
            view.viewport = Some(Viewport {
                start: 0,
                length: 144_000, // 6 quarter notes at 120 bpm, 48 kHz
            });
            cx.notify();
        });
        visual.run_until_parked();

        let bounds = visual.debug_bounds("gain-lane-plot").unwrap();
        let pt_pos = |beat_q: u64, gain: f32| {
            let x = bounds.origin.x + bounds.size.width * (beat_q as f32 / 6.0);
            let y = bounds.origin.y + bounds.size.height * (1.0 - gain_display_position(gain));
            gpui_point(x, y)
        };

        // Blank drag across p0 (beat 1) and p1 (beat 2) marquees both without adding a point.
        let m_start = gpui_point(bounds.origin.x + px(4.0), bounds.origin.y + px(2.0));
        let m_end = gpui_point(
            bounds.origin.x + bounds.size.width * (2.6 / 6.0),
            bounds.origin.y + bounds.size.height - px(2.0),
        );
        visual.simulate_mouse_down(m_start, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(m_end, Some(MouseButton::Left), Modifiers::default());
        visual.simulate_mouse_up(m_end, MouseButton::Left, Modifiers::default());
        entity.read_with(&visual, |view, _| {
            assert_eq!(
                view.worker_requests_pending, 0,
                "marquee must not add a point"
            );
            assert_eq!(
                view.tracks.gain_lane.effective_selected(),
                vec![p0.beat, p1.beat]
            );
        });

        // Shift+click on p2 adds p2 to the group.
        let p2_pos = pt_pos(4, 1.5);
        let shift = Modifiers {
            shift: true,
            ..Modifiers::default()
        };
        visual.simulate_mouse_down(p2_pos, MouseButton::Left, shift);
        visual.simulate_mouse_up(p2_pos, MouseButton::Left, shift);
        entity.read_with(&visual, |view, _| {
            assert_eq!(
                view.tracks.gain_lane.effective_selected(),
                vec![p0.beat, p1.beat, p2.beat]
            );
        });

        // Cmd+click on p2 toggles p2 back out of the group.
        let cmd = Modifiers {
            platform: true,
            ..Modifiers::default()
        };
        visual.simulate_mouse_down(p2_pos, MouseButton::Left, cmd);
        visual.simulate_mouse_up(p2_pos, MouseButton::Left, cmd);
        entity.read_with(&visual, |view, _| {
            assert_eq!(
                view.tracks.gain_lane.effective_selected(),
                vec![p0.beat, p1.beat]
            );
        });

        // Group drag p0 rightward by 1 beat -> moves both p0 and p1 together in ONE Replace edit.
        let p0_pos = pt_pos(1, 0.5);
        let drag_to = pt_pos(2, 0.5);
        visual.simulate_mouse_down(p0_pos, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(drag_to, Some(MouseButton::Left), Modifiers::default());
        visual.run_until_parked();
        entity.update(&mut visual, |view, _| {
            let competing_gain_edit = Request::GainLane {
                project_generation: view.project_generation,
                revision: view.state.as_ref().unwrap().revision,
                track,
                edit: GainLaneEdit::Clear,
            };
            let clear_admitted = view.enqueue(competing_gain_edit);
            let undo_admitted = view.enqueue(Request::Undo);
            assert_eq!(
                (clear_admitted, undo_admitted),
                (false, false),
                "independent edits must wait until the group drag ends"
            );
            assert!(view.tracks.gain_lane.group_draft.is_some());
            assert_eq!(view.worker_requests_pending, 0);
            assert_eq!(
                view.automation_drag_status().as_deref(),
                Some("gain · -6.0 db")
            );
        });
        assert!(
            visual
                .debug_bounds("editor-automation-drag-value")
                .is_some()
        );
        visual.simulate_mouse_up(drag_to, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        entity.read_with(&visual, |view, _| {
            assert_eq!(view.automation_drag_status(), None);
        });
        assert!(
            visual
                .debug_bounds("editor-automation-drag-value")
                .is_none()
        );
        let replaced_points = entity.read_with(&visual, |view, _| {
            assert_eq!(
                view.worker_requests_pending, 1,
                "group move emits one request"
            );
            let pending = view
                .tracks
                .gain_lane
                .pending
                .as_ref()
                .expect("pending group move");
            match &pending.edit {
                GainLaneEdit::Replace(points) => points.clone(),
                other => panic!("expected GainLaneEdit::Replace, got {other:?}"),
            }
        });
        assert_eq!(replaced_points.len(), 3);
        assert!(replaced_points[0].beat > p0.beat);
        assert!(replaced_points[1].beat > p1.beat);
        assert_eq!(
            replaced_points[2].beat, p2.beat,
            "unselected p2 stays fixed"
        );

        // Executing that single GainLaneEdit::Replace command reverts cleanly in ONE Undo step.
        model
            .execute(Command::from(
                hex_project::AutomationCommand::ReplaceTrackGainEnvelope {
                    track,
                    points: replaced_points,
                },
            ))
            .unwrap();
        assert_ne!(
            model.project().track(track).unwrap().gain_envelope(),
            initial_envelope.as_slice()
        );
        assert!(model.undo());
        assert_eq!(
            model.project().track(track).unwrap().gain_envelope(),
            initial_envelope.as_slice()
        );
    }

    #[gpui::test]
    fn inline_gain_lane_marquee_and_group_delete_commit_in_one_undo(cx: &mut TestAppContext) {
        use hex_project::{Command, Created, Editor, GainInterpolation, GainPoint, Project};
        use std::sync::Arc;

        let p0 = GainPoint {
            incoming_gain: None,
            beat: BeatTime::from_quarters(1).unwrap(),
            gain: 0.5,
            outgoing: GainInterpolation::Linear,
        };
        let p1 = GainPoint {
            incoming_gain: None,
            beat: BeatTime::from_quarters(2).unwrap(),
            gain: 1.0,
            outgoing: GainInterpolation::Linear,
        };
        let p2 = GainPoint {
            incoming_gain: None,
            beat: BeatTime::from_quarters(4).unwrap(),
            gain: 1.5,
            outgoing: GainInterpolation::Linear,
        };
        let mut model = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        let Created::Track(track) = model
            .execute(Command::from(hex_project::TrackCommand::AddTrack {
                name: "g".into(),
            }))
            .unwrap()
        else {
            panic!("track")
        };
        model
            .execute(Command::from(
                hex_project::AutomationCommand::ReplaceTrackGainEnvelope {
                    track,
                    points: vec![p0, p1, p2],
                },
            ))
            .unwrap();
        let initial_envelope = model
            .project()
            .track(track)
            .unwrap()
            .gain_envelope()
            .to_vec();

        let (handle, entity) = crate::editor::clip_drag_ui_test::editor_window(
            cx,
            model.project().clone(),
            Arc::default(),
        );
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(880.0), px(540.0)));
        entity.update(&mut visual, |view, cx| {
            view.tracks.gain_lane.track = Some(track);
            view.toggle_automation_view(cx);
            assert!(view.tracks.automation_view.enabled);
            view.viewport = Some(Viewport {
                start: 0,
                length: 144_000,
            });
            cx.notify();
        });
        visual.run_until_parked();

        let selector =
            Box::leak(format!("arrangement-automation-plot-{}", track.value()).into_boxed_str());
        let bounds = visual
            .debug_bounds(selector)
            .expect("inline gain lane plot");
        let m_start = gpui_point(bounds.origin.x + px(4.0), bounds.origin.y + px(2.0));
        let m_end = gpui_point(
            bounds.origin.x + bounds.size.width * (2.6 / 6.0),
            bounds.origin.y + bounds.size.height - px(2.0),
        );
        visual.simulate_mouse_down(m_start, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(m_end, Some(MouseButton::Left), Modifiers::default());
        visual.simulate_mouse_up(m_end, MouseButton::Left, Modifiers::default());
        entity.read_with(&visual, |view, _| {
            assert_eq!(
                view.tracks.gain_lane.effective_selected(),
                vec![p0.beat, p1.beat]
            );
        });

        // Delete selected group -> single GainLaneEdit::Replace keeping only p2, reverted in ONE Undo.
        entity.update(&mut visual, |view, cx| {
            assert!(view.delete_selected_gain_points(cx));
            assert_eq!(view.worker_requests_pending, 1);
            assert!(view.tracks.gain_lane.effective_selected().is_empty());
        });
        model
            .execute(Command::from(
                hex_project::AutomationCommand::ReplaceTrackGainEnvelope {
                    track,
                    points: vec![p2],
                },
            ))
            .unwrap();
        assert_eq!(model.project().track(track).unwrap().gain_envelope(), &[p2]);
        assert!(model.undo());
        assert_eq!(
            model.project().track(track).unwrap().gain_envelope(),
            initial_envelope.as_slice()
        );
    }

    #[gpui::test]
    fn inline_gain_lane_double_click_delete_and_hold_s_vertical_snap(cx: &mut TestAppContext) {
        use hex_project::{Command, Created, Editor, GainInterpolation, GainPoint, Project};
        use std::sync::Arc;

        cx.update(crate::editor::bind_editor_keys);
        let p0 = GainPoint {
            incoming_gain: None,
            beat: BeatTime::from_quarters(1).unwrap(),
            gain: 0.5,
            outgoing: GainInterpolation::Linear,
        };
        let p1 = GainPoint {
            incoming_gain: None,
            beat: BeatTime::from_quarters(2).unwrap(),
            gain: 1.5,
            outgoing: GainInterpolation::Linear,
        };
        let p2 = GainPoint {
            incoming_gain: None,
            beat: BeatTime::from_quarters(4).unwrap(),
            gain: 0.8,
            outgoing: GainInterpolation::Linear,
        };
        let mut model = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        let Created::Track(track) = model
            .execute(Command::from(hex_project::TrackCommand::AddTrack {
                name: "g".into(),
            }))
            .unwrap()
        else {
            panic!("track")
        };
        model
            .execute(Command::from(
                hex_project::AutomationCommand::ReplaceTrackGainEnvelope {
                    track,
                    points: vec![p0, p1, p2],
                },
            ))
            .unwrap();
        let (handle, entity) = crate::editor::clip_drag_ui_test::editor_window(
            cx,
            model.project().clone(),
            Arc::default(),
        );
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(880.0), px(540.0)));
        let viewport = Viewport {
            start: 0,
            length: 144_000,
        };
        visual.update(|window, cx| {
            entity.update(cx, |view, cx| {
                view.tracks.gain_lane.track = Some(track);
                view.toggle_automation_view(cx);
                view.viewport = Some(viewport);
                view.focus.focus(window);
                cx.notify();
            });
        });
        visual.run_until_parked();

        let selector =
            Box::leak(format!("arrangement-automation-plot-{}", track.value()).into_boxed_str());
        let bounds = visual
            .debug_bounds(selector)
            .expect("inline gain lane plot");
        let rect = [
            f32::from(bounds.origin.x),
            f32::from(bounds.origin.y),
            f32::from(bounds.size.width),
            f32::from(bounds.size.height),
        ];
        let pos_of = |pt: GainPoint| {
            let frame = model.project().tempo_map().beat_to_frame(pt.beat).unwrap();
            let x = rect[0] + viewport.fraction(frame).unwrap() * rect[2];
            let y = rect[1] + rect[3] * (1.0 - gain_display_position(pt.gain));
            gpui_point(px(x), px(y))
        };
        let p0_pos = pos_of(p0);
        let p1_pos = pos_of(p1);

        // 1. Start dragging p0, press & hold S, hover p1 -> beat stays locked and gain snaps to p1.gain.
        assert!(
            visual
                .debug_bounds("editor-automation-drag-value")
                .is_none()
        );
        visual.simulate_mouse_down(p0_pos, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        entity.read_with(&visual, |view, _| {
            assert_eq!(
                view.automation_drag_status().as_deref(),
                Some(format!("gain · {}", format_gain_db(p0.gain)).as_str())
            );
        });
        assert!(
            visual
                .debug_bounds("editor-automation-drag-value")
                .is_some()
        );
        visual.simulate_event(gpui::KeyDownEvent {
            keystroke: gpui::Keystroke::parse("s").unwrap(),
            is_held: false,
        });
        visual.run_until_parked();
        entity.read_with(&visual, |view, _| {
            let draft = view.tracks.gain_lane.draft.expect("active gain draft");
            assert!(draft.snap.is_some(), "holding S enters vertical snap mode");
            assert_eq!(
                view.automation_drag_status().as_deref(),
                Some(format!("gain · {} · snap", format_gain_db(p0.gain)).as_str())
            );
            assert!(
                !view
                    .state
                    .as_ref()
                    .unwrap()
                    .project
                    .track(track)
                    .unwrap()
                    .soloed(),
                "holding S during gain node drag does not toggle track solo"
            );
            assert_eq!(view.worker_requests_pending, 0);
        });
        visual.simulate_mouse_move(p1_pos, Some(MouseButton::Left), Modifiers::default());
        visual.run_until_parked();
        entity.read_with(&visual, |view, _| {
            let draft = view.tracks.gain_lane.draft.expect("active gain draft");
            let snap = draft.snap.expect("snap active");
            assert_eq!(snap.target.map(|t| t.beat), Some(p1.beat));
            assert_eq!(draft.point.beat, p0.beat, "horizontal beat stays locked");
            assert_eq!(
                draft.point.gain, p1.gain,
                "gain snaps vertically to hovered node"
            );
            assert_eq!(
                view.automation_drag_status().as_deref(),
                Some(format!("gain · {} · snapped", format_gain_db(p1.gain)).as_str())
            );
        });
        // Release S then immediately release mouse -> commits snapped gain at locked beat.
        visual.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("s").unwrap(),
        });
        visual.simulate_mouse_up(p1_pos, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        assert!(
            visual
                .debug_bounds("editor-automation-drag-value")
                .is_none()
        );
        entity.update(&mut visual, |view, _| {
            assert!(view.tracks.gain_lane.draft.is_none());
            assert_eq!(view.automation_drag_status(), None);
            assert!(
                view.tracks.gain_lane.pending.is_some(),
                "snapped gain pending"
            );
            assert_eq!(
                view.tracks
                    .gain_lane
                    .display_draft(track)
                    .map(|d| d.point.beat),
                Some(p0.beat)
            );
            assert_eq!(
                view.tracks
                    .gain_lane
                    .display_draft(track)
                    .map(|d| d.point.gain),
                Some(p1.gain)
            );
            view.retire_pending_gain();
            view.worker_requests_pending = 0;
        });
        visual.run_until_parked();

        // 2. Double-clicking p1 deletes p1 immediately without starting a drag.
        visual.simulate_event(gpui::MouseDownEvent {
            button: MouseButton::Left,
            position: p1_pos,
            modifiers: Modifiers::default(),
            click_count: 1,
            first_mouse: false,
        });
        visual.simulate_mouse_up(p1_pos, MouseButton::Left, Modifiers::default());
        visual.simulate_event(gpui::MouseDownEvent {
            button: MouseButton::Left,
            position: p1_pos,
            modifiers: Modifiers::default(),
            click_count: 2,
            first_mouse: false,
        });
        visual.simulate_mouse_up(p1_pos, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        entity.read_with(&visual, |view, _| {
            assert!(
                view.tracks.gain_lane.draft.is_none(),
                "double-click delete does not start a draft"
            );
            assert_eq!(view.worker_requests_pending, 1);
            assert!(view.tracks.gain_lane.effective_selected().is_empty());
        });
    }
}
