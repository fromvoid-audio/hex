use super::*;
use gpui::{TestAppContext, VisualTestContext};
use hex_project::{Command, Created, Editor, Project};

pub(in crate::editor) fn sampler_text(view: &EditorView, cx: &gpui::App) -> String {
    view.device_panel
        .sampler_parameter
        .controls
        .get(&SamplerParameter::AttackMs)
        .unwrap()
        .entity
        .read(cx)
        .display_text()
        .to_owned()
}

fn numeric_sampler_fixture(
    cx: &mut TestAppContext,
) -> (
    VisualTestContext,
    gpui::Entity<EditorView>,
    TrackId,
    hex_project::DeviceId,
) {
    cx.update(super::super::bind_editor_keys);
    let mut authored = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Track(track) = authored
        .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
            name: "sampler".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    let Created::Asset(asset) = authored
        .execute(Command::from(hex_project::ClipCommand::AddAsset {
            path: "original.wav".into(),
            sample_rate: 48_000,
            frames: 4,
        }))
        .unwrap()
    else {
        panic!("asset")
    };
    let state =
        hex_engine::native_device_resources::current_sampler_fixture::one_shot_state(4, asset)
            .unwrap();
    let Created::Device(device) = authored
        .execute(Command::from(
            hex_project::DeviceCommand::InsertInstrument { track, state },
        ))
        .unwrap()
    else {
        panic!("device")
    };
    let Created::Clip(clip) = authored
        .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
            track,
            start: hex_project::BeatTime::ZERO,
            length: hex_project::BeatTime::ONE,
        }))
        .unwrap()
    else {
        panic!("clip")
    };
    let (window, editor) = super::super::clip_drag_ui_test::editor_window(
        cx,
        authored.project().clone(),
        Arc::default(),
    );
    let mut visual = VisualTestContext::from_window(window, cx);
    editor.update(&mut visual, |view, cx| {
        view.selected_track = Some(track);
        view.selected_clip = Some(clip);
        view.device_panel.owner = Some(device_panel::DevicePanelOwner::Track(track));
        view.device_panel.active = true;
        view.audio_detail.clip_view_open = true;
        cx.notify();
    });
    visual.run_until_parked();
    (visual, editor, track, device)
}

#[gpui::test]
fn unrelated_edit_preserves_sampler_numeric_text_and_valid_commit(cx: &mut TestAppContext) {
    let (mut visual, editor, track, device) = numeric_sampler_fixture(cx);
    let selector = Box::leak(format!("sampler-attack-{}-value", device.value()).into_boxed_str());
    let position = visual.debug_bounds(selector).unwrap().center();
    visual.simulate_click(position, gpui::Modifiers::default());
    visual.simulate_keystrokes("cmd-a");
    visual.simulate_input("invalid");
    editor.update(&mut visual, |view, cx| {
        let control = view
            .device_panel
            .sampler_parameter
            .controls
            .get(&SamplerParameter::AttackMs)
            .unwrap();
        assert!(control.edit_state.is_editing());
        assert_eq!(control.entity.read(cx).display_text(), "invalid");
        assert!(!view.enqueue(Request::Edit(Command::from(
            hex_project::TrackCommand::Mute { track, muted: true }
        ))));
        let generation = view.project_generation;
        let revision = view.state.as_ref().unwrap().revision;
        assert!(!view.enqueue(Request::GainLane {
            project_generation: generation,
            revision,
            track,
            edit: hex_session::service::GainLaneEdit::Clear,
        }));
        assert!(!view.enqueue(Request::ImportToTrack {
            path: "other.wav".into(),
            track,
            start: 0,
        }));
        let asset = view
            .state
            .as_ref()
            .unwrap()
            .project
            .assets()
            .next()
            .unwrap()
            .id();
        assert!(!view.enqueue(Request::RelinkMedia([(asset, "other.wav".into())].into(),)));
        assert!(!view.enqueue(Request::EditArrangementSection {
            project_generation: generation,
            revision,
            command: Command::from(hex_project::SectionCommand::AddArrangementSection {
                name: "section".into(),
                color: hex_project::ElementColor::Cyan,
                start: hex_project::BeatTime::ZERO,
                end: hex_project::BeatTime::ONE,
            }),
        }));
        view.duplicate_selected();
        assert!(!view.interaction.duplicate_intent.is_pending());
        let control = view
            .device_panel
            .sampler_parameter
            .controls
            .get(&SamplerParameter::AttackMs)
            .unwrap();
        assert_eq!(control.entity.read(cx).display_text(), "invalid");
        assert_eq!(view.worker_requests_pending, 0);
    });
    visual.simulate_keystrokes("cmd-a");
    visual.simulate_input("100");
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    editor.update(&mut visual, |view, _| {
        assert!(view.device_panel.sampler_parameter.pending.is_some());
        assert_eq!(view.worker_requests_pending, 1);
    });
}

#[gpui::test]
fn clipboard_edits_refuse_while_copy_and_sampler_text_remain_available(cx: &mut TestAppContext) {
    let (mut visual, editor, track, device) = numeric_sampler_fixture(cx);
    let selector = Box::leak(format!("sampler-attack-{}-value", device.value()).into_boxed_str());
    let position = visual.debug_bounds(selector).unwrap().center();
    visual.simulate_click(position, gpui::Modifiers::default());
    visual.simulate_keystrokes("cmd-a");
    visual.simulate_input("invalid");
    editor.update(&mut visual, |view, cx| {
        let generation = view.project_generation;
        let revision = view.state.as_ref().unwrap().revision;
        let range = hex_project::TimeRange::new(vec![track], 0, 1_024).unwrap();
        for request in [
            Request::CutTimeRange(range.clone()),
            Request::TrackClipboard {
                project_generation: generation,
                revision,
                action: hex_session::service::TrackClipboardAction::Cut(
                    hex_project::TrackSelectionIds::new(&[track]).unwrap(),
                ),
            },
            Request::DeviceClipboard {
                project_generation: generation,
                revision,
                action: hex_session::service::DeviceClipboardAction::Cut {
                    owner: hex_project::DeviceChainOwner::Track(track),
                    selected: hex_project::DeviceSelectionIds::new(&[device]).unwrap(),
                },
            },
        ] {
            assert!(!view.enqueue(request));
        }
        assert_eq!(view.worker_requests_pending, 0);
        assert!(view.enqueue(Request::CopyTimeRange(range)));
        assert_eq!(view.worker_requests_pending, 1);
        assert_eq!(sampler_text(view, cx), "invalid");
    });
}

#[gpui::test]
fn unrelated_edit_refuses_during_sampler_drag_and_release_commits(cx: &mut TestAppContext) {
    let (mut visual, editor, track, device) = numeric_sampler_fixture(cx);
    let selector = Box::leak(format!("sampler-attack-{}-value", device.value()).into_boxed_str());
    let position = visual.debug_bounds(selector).unwrap().center();
    visual.simulate_mouse_down(
        position,
        gpui::MouseButton::Left,
        gpui::Modifiers::default(),
    );
    let moved = position - gpui::point(gpui::px(0.0), gpui::px(12.0));
    visual.simulate_mouse_move(
        moved,
        Some(gpui::MouseButton::Left),
        gpui::Modifiers::default(),
    );
    editor.update(&mut visual, |view, _| {
        let preview = view
            .service
            .held_sampler_audition_for_test()
            .expect("attack must reach audio before release");
        assert_eq!(preview.device, device);
        assert!(matches!(
            preview.edit,
            hex_session::service::SamplerDrag::Parameter {
                parameter: SamplerParameter::AttackMs,
                pad: None,
                ..
            }
        ));
        assert!(
            view.device_panel
                .sampler_parameter
                .controls
                .get(&SamplerParameter::AttackMs)
                .unwrap()
                .gesture
                .is_some()
        );
        assert!(!view.enqueue(Request::Edit(Command::from(
            hex_project::TrackCommand::Mute { track, muted: true }
        ))));
        assert_eq!(view.worker_requests_pending, 0);
    });
    visual.simulate_mouse_up(moved, gpui::MouseButton::Left, gpui::Modifiers::default());
    visual.run_until_parked();
    editor.update(&mut visual, |view, _| {
        assert!(view.device_panel.sampler_parameter.pending.is_some());
        assert_eq!(view.worker_requests_pending, 1);
    });
}

#[gpui::test]
fn source_hints_and_paint_require_same_view_source_facts_and_context(cx: &mut TestAppContext) {
    let mut authored = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Track(track) = authored
        .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
            name: "sampler".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    let Created::Asset(asset) = authored
        .execute(Command::from(hex_project::ClipCommand::AddAsset {
            path: "original.wav".into(),
            sample_rate: 48_000,
            frames: 4,
        }))
        .unwrap()
    else {
        panic!("asset")
    };
    let Created::Asset(other_asset) = authored
        .execute(Command::from(hex_project::ClipCommand::AddAsset {
            path: "other.wav".into(),
            sample_rate: 48_000,
            frames: 4,
        }))
        .unwrap()
    else {
        panic!("other asset")
    };
    let state =
        hex_engine::native_device_resources::current_sampler_fixture::one_shot_state(4, asset)
            .unwrap();
    let Created::Device(device) = authored
        .execute(Command::from(
            hex_project::DeviceCommand::InsertInstrument { track, state },
        ))
        .unwrap()
    else {
        panic!("device")
    };
    let Created::Device(neighbor) = authored
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: hex_engine::default_native_device_state(
                hex_lattice_contract::DeviceTypeId::from_static("hex.utility"),
            )
            .unwrap(),
        }))
        .unwrap()
    else {
        panic!("neighbor")
    };
    let original = authored.project().clone();
    let facts = hex_project::OriginalSourceFacts::new(1, [7; 32]).unwrap();
    let wrong = hex_project::OriginalSourceFacts::new(1, [8; 32]).unwrap();
    let (window, editor) =
        super::super::clip_drag_ui_test::editor_window(cx, original.clone(), Arc::default());
    let mut visual = VisualTestContext::from_window(window, cx);
    let selector = Box::leak(format!("sampler-start-{}-value", device.value()).into_boxed_str());
    for case in 0..9 {
        let valid = case <= 1;
        let mut snapshot = original.snapshot();
        if case != 0 {
            snapshot.assets[0].original_source = Some(if case == 2 { wrong } else { facts });
        }
        let mut project = Project::from_snapshot(snapshot).unwrap();
        if case == 0 {
            let mut state =
                hex_engine::native_device_resources::current_sampler_fixture::classic_loop_state(
                    4, asset, 0.001,
                )
                .unwrap();
            for (parameter, value) in [
                (SamplerParameter::LoopStartFrame, 1.0),
                (SamplerParameter::LoopEndFrame, 3.0),
                (SamplerParameter::StartFrame, 1.0),
                (SamplerParameter::EndFrame, 3.0),
            ] {
                state = hex_engine::patch_sampler_parameter_on_control(parameter, &state, value)
                    .unwrap();
            }
            let mut editor = Editor::new(project, 16).unwrap();
            editor
                .execute(Command::from(
                    hex_project::DeviceCommand::ReplaceDeviceState { device, state },
                ))
                .unwrap();
            project = editor.project().clone();
        }
        let pcm: &[[f32; 2]] = if case == 4 {
            &[[0.5, -0.25]; 3]
        } else {
            &[[0.5, -0.25]; 4]
        };
        let fixture = hex_session::source_overview_test_support::Fixture::new(
            if case == 5 { other_asset } else { asset },
            pcm,
            if case == 3 { 44_100 } else { 48_000 },
            facts,
            None,
        )
        .unwrap();
        let context = hex_engine::AudioSourceContext {
            project_generation: if case == 6 { 1 } else { 2 },
            editor_revision: if case == 7 { 6 } else { 7 },
        };
        let cache = if case == 8 {
            hex_session::OriginalSourceOverviews::default()
        } else {
            fixture.view(context)
        };
        editor.update(cx, |view, cx| {
            view.state = Some(Arc::new(hex_session::service::ViewState {
                canonical_audio_source: None,
                comparison_audio: None,
                project: Arc::new(project),
                // A matching ordinary derivative waveform is never authority
                // for a native original when its qualified overview is absent.
                waveforms: Arc::new(std::collections::BTreeMap::from([(
                    asset,
                    Arc::new(
                        hex_media::waveform::Waveform::from_peaks(
                            4,
                            vec![
                                [hex_media::waveform::Peak {
                                    min: -0.25,
                                    max: 0.5
                                }; 2];
                                4
                            ],
                        )
                        .unwrap(),
                    ),
                )])),
                source_overviews: cache,
                audio_clip_waveforms: Default::default(),
                midi_preview: Arc::default(),
                gain_preview: Ok(Arc::default()),
                timeline_frames: 384_000,
                can_undo: false,
                can_redo: false,
                revision: 7,
                unsaved: true,
                document_path: None,
            }));
            view.project_generation = 2;
            view.selected_track = Some(track);
            view.device_panel.owner = Some(device_panel::DevicePanelOwner::Track(track));
            view.device_panel.active = true;
            view.audio_detail.clip_view_open = true;
            let metadata = view.state.as_ref().unwrap().project.asset(asset).unwrap();
            assert_eq!(
                view.sampler_source_overview(metadata).is_some(),
                valid,
                "case{case}"
            );
            let target = Target {
                generation: 2,
                revision: 7,
                owner: hex_session::service::SamplerParameterOwner::Track(track),
                device,
                parameter: SamplerParameter::StartFrame,
            };
            assert_eq!(
                target.current(view),
                valid,
                "a hidden source-bound control cannot dispatch using an old target: case{case}"
            );
            cx.notify();
        });
        visual.run_until_parked();
        if case == 0 {
            for prefix in [
                "device-drag-title",
                "device-bypass",
                "instrument-replace",
                "instrument-remove",
            ] {
                let selector = Box::leak(format!("{prefix}-{}", device.value()).into_boxed_str());
                assert!(
                    visual.debug_bounds(selector).is_some(),
                    "loaded sampler retains the ordinary {prefix} action without an audio output"
                );
            }
            for width in [1600.0, 900.0] {
                visual.simulate_resize(gpui::size(gpui::px(width), gpui::px(700.0)));
                visual.run_until_parked();
                let waveform = visual.debug_bounds("sampler-source-waveform").unwrap();
                // TestWindow currently renders at 2x. The 1x shape oracle is in
                // overview_waveform; physical 1x display acceptance is separate.
                let scale = visual.update(|window, _| window.scale_factor());
                assert_eq!(scale, 2.0);
                let canvas_bounds = gpui::Bounds::new(
                    waveform.origin,
                    gpui::size(waveform.size.width, waveform.size.height - gpui::px(14.0)),
                );
                editor.read_with(&visual, |view, _| {
                    let source = super::super::overview_waveform::Source::Sampler {
                        table: view.state.as_ref().unwrap().source_overviews.clone(),
                        asset,
                    };
                    let expected = super::super::waveform::waveform_column_count(
                        f32::from(canvas_bounds.size.width), scale,
                    );
                    assert!(expected > 128, "paint uses detailed device-pixel columns");
                    assert_eq!(
                        view.timeline_caches.overview_waveform_cache.borrow().prepared_columns(&source, canvas_bounds, scale),
                        Some(expected),
                        "actual sampler canvas must prepare geometry at its rendered bounds after resize",
                    );
                });
                let controls = visual.debug_bounds("sampler-controls").unwrap();
                let panel = visual.debug_bounds("device-panel").unwrap();
                assert!(
                    waveform.size.width >= gpui::px(640.0)
                        && waveform.size.width >= controls.size.width * 0.63,
                    "source must dominate the wide sampler, not remain a thumbnail: {waveform:?}"
                );
                assert!(
                    waveform.size.height >= gpui::px(96.0),
                    "waveform must retain useful vertical detail: {waveform:?}"
                );
                assert!(
                    waveform.bottom() <= controls.top(),
                    "controls belong below the sample"
                );
                assert!(
                    controls.size.height <= gpui::px(40.0),
                    "compact controls must preserve sample space: {controls:?}"
                );
                assert_eq!(
                    panel.size.height,
                    gpui::px(super::super::device_panel::DEVICE_PANEL_HEIGHT),
                    "device panel remains fixed height"
                );
                let region = visual.debug_bounds("sampler-source-active-region").unwrap();
                let start = visual.debug_bounds("sampler-source-start").unwrap();
                let end = visual.debug_bounds("sampler-source-end").unwrap();
                assert!(
                    (f32::from(region.left() - waveform.left()) / f32::from(waveform.size.width)
                        - 0.25)
                        .abs()
                        < 0.002
                );
                assert!(
                    (f32::from(region.size.width) / f32::from(waveform.size.width) - 0.5).abs()
                        < 0.002
                );
                assert!((f32::from(start.left() - region.left())).abs() <= 1.0);
                assert!((f32::from(end.left() - region.right())).abs() <= 1.0);
            }
            let rail = visual.debug_bounds("device-chain-scroll").unwrap();
            visual.simulate_event(gpui::ScrollWheelEvent {
                position: rail.center(),
                delta: gpui::ScrollDelta::Pixels(gpui::point(gpui::px(-10_000.0), gpui::px(0.0))),
                ..Default::default()
            });
            visual.run_until_parked();
            let neighbor_selector =
                Box::leak(format!("effect-device-{}", neighbor.value()).into_boxed_str());
            let neighbor = visual.debug_bounds(neighbor_selector).unwrap();
            assert!(
                neighbor.left() >= rail.left() && neighbor.right() <= rail.right(),
                "neighbor remains reachable by horizontal scrolling: {neighbor:?} within {rail:?}"
            );
        }
        assert_eq!(
            visual.debug_bounds("sampler-source-waveform").is_some(),
            valid,
            "case{case}"
        );
        assert_eq!(visual.debug_bounds(selector).is_some(), valid, "case{case}");
    }
    editor.update(cx, |view, _| {
        view.recording.computer_keyboard.enabled = true;
        view.recording.computer_keyboard.suspended = false;
        assert!(view.tick_computer_keyboard());
        assert!(
            view.recording.computer_keyboard.input.is_some(),
            "sampler keyboard preparation uses the ordinary input without a private output epoch"
        );
        assert_eq!(view.recording.computer_keyboard.target, Some((2, 7, track)));
        view.cancel_computer_keyboard();
        view.recording.computer_keyboard.enabled = false;
    });
}

/// Snapshot the actual adapter receipt after its ordinary Service submission.
pub(in crate::editor) fn pending_slice_request(
    view: &EditorView,
) -> Option<hex_session::service::SamplerSliceEditRequest> {
    let pending = view.device_panel.sampler_parameter.pending.as_ref()?;
    let PendingTarget::Slice {
        generation,
        revision,
        owner,
        device,
        edit,
    } = &pending.target
    else {
        return None;
    };
    Some(hex_session::service::SamplerSliceEditRequest {
        request_id: pending.id,
        project_generation: *generation,
        revision: *revision,
        owner: *owner,
        device: *device,
        edit: edit.clone(),
        cancel: Arc::clone(&pending.cancel),
    })
}

pub(in crate::editor) fn pending_loop_region_request(
    view: &EditorView,
) -> Option<hex_session::service::SamplerLoopRegionEdit> {
    let pending = view.device_panel.sampler_parameter.pending.as_ref()?;
    let PendingTarget::LoopRegion {
        generation,
        revision,
        owner,
        device,
        loop_start,
        loop_end,
    } = pending.target
    else {
        return None;
    };
    Some(hex_session::service::SamplerLoopRegionEdit {
        request_id: pending.id,
        project_generation: generation,
        revision,
        owner,
        device,
        loop_start,
        loop_end,
        cancel: Arc::clone(&pending.cancel),
    })
}

pub(in crate::editor) fn pending_clear_request(
    view: &EditorView,
) -> Option<hex_session::service::SamplerClearEdit> {
    let pending = view.device_panel.sampler_parameter.pending.as_ref()?;
    let PendingTarget::Clear {
        generation,
        revision,
        owner,
        device,
    } = pending.target
    else {
        return None;
    };
    Some(hex_session::service::SamplerClearEdit {
        request_id: pending.id,
        project_generation: generation,
        revision,
        owner,
        device,
        cancel: Arc::clone(&pending.cancel),
    })
}

pub(in crate::editor) fn pending_request(
    view: &EditorView,
) -> Option<hex_session::service::SamplerParameterEdit> {
    let pending = view.device_panel.sampler_parameter.pending.as_ref()?;
    let PendingTarget::Parameter(target) = pending.target else {
        return None;
    };
    Some(hex_session::service::SamplerParameterEdit {
        request_id: pending.id,
        project_generation: target.generation,
        revision: target.revision,
        owner: target.owner,
        device: target.device,
        parameter: target.parameter,
        value: pending.value?,
        cancel: Arc::clone(&pending.cancel),
    })
}

pub(in crate::editor) fn rendered_control_value(
    view: &EditorView,
    parameter: SamplerParameter,
    cx: &gpui::App,
) -> Option<f64> {
    view.device_panel
        .sampler_parameter
        .controls
        .get(&parameter)
        .map(|control| control.entity.read(cx).value())
}

#[gpui::test]
fn scalar_sampler_preview_survives_repaints_until_matching_terminal(cx: &mut TestAppContext) {
    let (mut visual, editor, track, device) = numeric_sampler_fixture(cx);
    let selector = Box::leak(format!("sampler-attack-{}-value", device.value()).into_boxed_str());
    let position = visual.debug_bounds(selector).unwrap().center();
    visual.simulate_click(position, gpui::Modifiers::default());
    visual.simulate_keystrokes("cmd-a");
    visual.simulate_input("100");
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    for _ in 0..3 {
        editor.update(&mut visual, |_, cx| cx.notify());
        visual.run_until_parked();
        editor.read_with(&visual, |view, cx| {
            let pending = pending_request(view).expect("pending sampler edit");
            assert_eq!(
                pending.owner,
                hex_session::service::SamplerParameterOwner::Track(track)
            );
            assert_eq!(pending.value, 100.0);
            assert_eq!(
                rendered_control_value(view, SamplerParameter::AttackMs, cx),
                Some(100.0)
            );
        });
    }
    editor.update(&mut visual, |view, _| {
        let pending = pending_request(view).unwrap();
        view.finish_sampler_parameter(Some(pending.request_id + 1));
        assert!(view.sampler_parameter_pending());
        let old = view.state.as_ref().unwrap();
        let mut event = super::super::arrangement_main_track_ui_test::completed_event(old);
        let installed = Arc::get_mut(&mut event.state).unwrap();
        let current = installed.project.device(device).unwrap().state();
        let patched = hex_engine::patch_sampler_parameter_on_control(
            SamplerParameter::AttackMs,
            current,
            100.0,
        )
        .unwrap();
        let mut model = Editor::new((*installed.project).clone(), 16).unwrap();
        model
            .execute(Command::from(
                hex_project::DeviceCommand::ReplaceDeviceState {
                    device,
                    state: patched,
                },
            ))
            .unwrap();
        installed.project = Arc::new(model.project().clone());
        event.sampler_edit_complete = Some(pending.request_id);
        view.receive(event);
        assert!(!view.sampler_parameter_pending());
    });
    visual.run_until_parked();
    editor.read_with(&visual, |view, cx| {
        assert_eq!(
            rendered_control_value(view, SamplerParameter::AttackMs, cx),
            Some(100.0)
        );
        assert_eq!(
            hex_engine::sampler_parameter_value_on_control(
                SamplerParameter::AttackMs,
                view.state
                    .as_ref()
                    .unwrap()
                    .project
                    .device(device)
                    .unwrap()
                    .state()
            )
            .unwrap(),
            100.0
        );
    });
}

pub(in crate::editor) fn control_editing(
    view: &EditorView,
    parameter: SamplerParameter,
    cx: &gpui::App,
) -> bool {
    view.device_panel
        .sampler_parameter
        .controls
        .get(&parameter)
        .is_some_and(|control| control.entity.read(cx).is_editing())
}

#[gpui::test]
fn sampler_formatting_gain_db_envelope_adaptive_drag_and_missing_overview_layout(
    cx: &mut TestAppContext,
) {
    let (mut visual, editor, _, _) = numeric_sampler_fixture(cx);
    visual.simulate_resize(gpui::size(gpui::px(1600.0), gpui::px(700.0)));
    visual.run_until_parked();

    editor.read_with(&visual, |view, cx| {
        let gain_text = view
            .device_panel
            .sampler_parameter
            .controls
            .get(&SamplerParameter::Gain)
            .unwrap()
            .entity
            .read(cx)
            .display_text()
            .to_owned();
        assert!(
            gain_text.contains("db"),
            "gain must render in dB, got {gain_text}"
        );

        let attack_text = sampler_text(view, cx);
        assert!(
            !attack_text.contains("0.000000"),
            "envelope must not format with 6 decimals, got {attack_text}"
        );
        assert!(
            attack_text.ends_with("ms"),
            "short attack should render in ms, got {attack_text}"
        );

        let sustain_text = view
            .device_panel
            .sampler_parameter
            .controls
            .get(&SamplerParameter::SustainPercent)
            .unwrap()
            .entity
            .read(cx)
            .display_text()
            .to_owned();
        assert_eq!(sustain_text, "100.0 %");
    });

    // Missing source overview keeps StartFrame styled at SAMPLER_INLINE_VALUE_WIDTH (80 px).
    let start_bounds = visual.debug_bounds("sampler-start-control").unwrap();
    assert!(
        (f32::from(start_bounds.size.width) - SAMPLER_INLINE_VALUE_WIDTH).abs() <= 1.0,
        "missing-overview start control width was {:?}",
        start_bounds.size.width
    );

    // Adaptive log envelope drag traverses > 200 ms in a 60 px drag (instead of 60 ms linear),
    // and seconds formatting/parsing round-trips cleanly.
    let device = editor.read_with(&visual, |view, _| {
        view.state
            .as_ref()
            .unwrap()
            .project
            .track(view.selected_track.unwrap())
            .unwrap()
            .instrument()
            .unwrap()
            .id()
    });
    let attack_selector: &'static str = format!("sampler-attack-{}-value", device.value()).leak();
    let attack_center = visual.debug_bounds(attack_selector).unwrap().center();
    visual.simulate_mouse_down(
        attack_center,
        gpui::MouseButton::Left,
        gpui::Modifiers::default(),
    );
    let dragged_up = attack_center - gpui::point(gpui::px(0.0), gpui::px(60.0));
    visual.simulate_mouse_move(
        dragged_up,
        Some(gpui::MouseButton::Left),
        gpui::Modifiers::default(),
    );
    visual.run_until_parked();
    editor.read_with(&visual, |view, cx| {
        let value = view
            .device_panel
            .sampler_parameter
            .controls
            .get(&SamplerParameter::AttackMs)
            .unwrap()
            .entity
            .read(cx)
            .value();
        assert!(
            value > 200.0,
            "adaptive log drag should travel past 200 ms in 60 px, got {value}"
        );
    });
    visual.simulate_keystrokes("escape");
    visual.simulate_mouse_up(
        dragged_up,
        gpui::MouseButton::Left,
        gpui::Modifiers::default(),
    );
    visual.run_until_parked();

    visual.simulate_click(attack_center, gpui::Modifiers::default());
    visual.simulate_keystrokes("cmd-a");
    visual.simulate_input("1.5 s");
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        let pending = pending_request(view).expect("1.5 s envelope input submitted");
        assert!((pending.value - 1500.0).abs() < 1e-6);
    });
}

#[gpui::test]
fn sampler_tabs_expose_all_v4_controls_and_modulator_targets(cx: &mut TestAppContext) {
    cx.update(crate::editor::bind_editor_keys);
    let (mut visual, editor, _track, device) = numeric_sampler_fixture(cx);
    visual.simulate_resize(gpui::size(gpui::px(1600.), gpui::px(700.)));

    // Switch to Classic mode, attach an LFO modulator source, and arm mapping mode.
    editor.update(&mut visual, |view, cx| {
        view.audio_pub.document_audio_mode = hex_session::DocumentAudioMode::Resident;
        let old = view.state.as_ref().unwrap();
        let mut event = super::super::arrangement_main_track_ui_test::completed_event(old);
        let state = Arc::get_mut(&mut event.state).unwrap();
        state.revision = old.revision;
        let mut model = Editor::new((*state.project).clone(), 16).unwrap();
        let classic = hex_engine::patch_sampler_parameter_on_control(
            SamplerParameter::Mode,
            state.project.device(device).unwrap().state(),
            0.0,
        )
        .unwrap();
        model
            .execute(Command::from(
                hex_project::DeviceCommand::ReplaceDeviceState {
                    device,
                    state: classic,
                },
            ))
            .unwrap();
        let source_id =
            hex_project::ModulationSourceId::new(model.project().next_identity()).unwrap();
        let lfo_state = hex_devices::modulation::lfo::Settings::default()
            .encode()
            .unwrap();
        let bank = hex_project::DeviceModulation::new(
            vec![hex_project::Modulator {
                id: source_id,
                color: hex_project::ElementColor::ALL[0],
                enabled: true,
                state: lfo_state,
            }],
            Vec::new(),
        )
        .unwrap();
        model
            .execute(Command::from(
                hex_project::DeviceCommand::ReplaceDeviceModulation {
                    device,
                    modulation: bank,
                },
            ))
            .unwrap();
        state.project = Arc::new(model.project().clone());
        view.state = Some(event.state);
        view.device_panel.mapping_source = Some((
            device,
            crate::editor::device_panel::MappingOutput::main(source_id),
        ));
        cx.notify();
    });
    visual.run_until_parked();

    let assert_tab_fits =
        |visual: &mut VisualTestContext,
         tab_selector: &'static str,
         expected_controls: &[&'static str],
         expected_mod_ids: &[hex_lattice_contract::ParameterId]| {
            let tab = visual.debug_bounds(tab_selector).expect(tab_selector);
            visual.simulate_click(tab.center(), gpui::Modifiers::default());
            visual.run_until_parked();
            let controls = visual.debug_bounds("sampler-controls").unwrap();
            for selector in expected_controls {
                let bounds = visual.debug_bounds(selector).unwrap_or_else(|| {
                    panic!("missing {selector} on {tab_selector}");
                });
                assert!(
                    bounds.right() <= controls.right() + gpui::px(1.0),
                    "{selector} overflows sampler-controls on {tab_selector}: {bounds:?} > {controls:?}"
                );
            }
            for param_id in expected_mod_ids {
                let selector: &'static str = Box::leak(
                    format!("map-target-{}-{}", device.value(), param_id.value()).into_boxed_str(),
                );
                assert!(
                    visual.debug_bounds(selector).is_some(),
                    "missing modulator target overlay {selector} on {tab_selector}"
                );
            }
        };

    use hex_devices::sampler::catalog as cat;
    assert_tab_fits(
        &mut visual,
        "sampler-tab-main",
        &[
            "sampler-gain-control",
            "sampler-pitch-control",
            "sampler-start-control",
            "sampler-end-control",
            "sampler-loop-control",
            "sampler-attack-control",
            "sampler-decay-control",
            "sampler-sustain-control",
            "sampler-release-control",
        ],
        &[
            cat::GAIN,
            cat::TRANSPOSE,
            cat::SAMPLE_START,
            cat::SAMPLE_END,
            cat::LOOP_START,
            cat::LOOP_LENGTH,
            cat::ATTACK,
            cat::DECAY,
            cat::SUSTAIN,
            cat::RELEASE,
        ],
    );
    assert_tab_fits(
        &mut visual,
        "sampler-tab-playback",
        &[
            "sampler-mode-toggle",
            "sampler-gate-toggle",
            "sampler-reverse-toggle",
            "sampler-root-note-control",
            "sampler-detune-control",
            "sampler-pan-control",
            "sampler-velocity-control",
            "sampler-fade-in-control",
            "sampler-fade-out-control",
            "sampler-loop-mode-toggle",
            "sampler-crossfade-law-toggle",
        ],
        &[cat::DETUNE, cat::PAN],
    );
    assert_tab_fits(
        &mut visual,
        "sampler-tab-voice",
        &[
            "sampler-voices-control",
            "sampler-voice-mode-toggle",
            "sampler-glide-control",
            "sampler-choke-toggle",
            "sampler-bend-range-control",
            "sampler-amp-hold-control",
            "sampler-amp-curve-control",
            "sampler-interp-toggle",
            "sampler-loop-tail-toggle",
        ],
        &[],
    );
    assert_tab_fits(
        &mut visual,
        "sampler-tab-filter",
        &[
            "sampler-filter-mode-toggle",
            "sampler-filter-cutoff-control",
            "sampler-filter-res-control",
            "sampler-filter-drive-control",
            "sampler-filter-key-control",
            "sampler-filter-vel-control",
            "sampler-filter-env-control",
            "sampler-filter-attack-control",
            "sampler-filter-decay-control",
            "sampler-filter-sustain-control",
            "sampler-filter-release-control",
        ],
        &[cat::FILTER_CUTOFF, cat::FILTER_RESONANCE],
    );
    assert_tab_fits(
        &mut visual,
        "sampler-tab-mod",
        &[
            "sampler-pitch-env-control",
            "sampler-pitch-attack-control",
            "sampler-pitch-decay-control",
            "sampler-lfo-shape-toggle",
            "sampler-lfo-retrig-toggle",
            "sampler-lfo-rate-control",
            "sampler-lfo-pitch-control",
            "sampler-lfo-filter-control",
            "sampler-lfo-amp-control",
            "sampler-lfo-pan-control",
            "sampler-mod-wheel-control",
        ],
        &[cat::LFO_RATE, cat::LFO_PITCH, cat::LFO_FILTER, cat::LFO_AMP],
    );

    // Clicking a discrete toggle (LfoShape: Sine 0 -> Triangle 1) submits exact value 1.0.
    let lfo_shape = visual.debug_bounds("sampler-lfo-shape-toggle").unwrap();
    visual.simulate_click(lfo_shape.center(), gpui::Modifiers::default());
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        let pending = pending_request(view).expect("lfo shape toggle submitted");
        assert_eq!(pending.parameter, SamplerParameter::LfoShape);
        assert_eq!(pending.value, 1.0);
    });

    // Clear pending and verify MIDI note parsing on RootNote (`c4` -> 72.0).
    editor.update(&mut visual, |view, cx| {
        view.device_panel.sampler_parameter.pending = None;
        view.worker_requests_pending = 0;
        view.device_panel.mapping_source = None;
        cx.notify();
    });
    visual.run_until_parked();
    let playback_tab = visual.debug_bounds("sampler-tab-playback").unwrap();
    visual.simulate_click(playback_tab.center(), gpui::Modifiers::default());
    visual.run_until_parked();
    let root_note = visual.debug_bounds("sampler-root-note-control").unwrap();
    visual.simulate_click(
        gpui::point(root_note.center().x, root_note.bottom() - gpui::px(6.0)),
        gpui::Modifiers::default(),
    );
    visual.simulate_keystrokes("cmd-a");
    visual.simulate_input("c4");
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        let pending = pending_request(view).expect("root note c4 submitted");
        assert_eq!(pending.parameter, SamplerParameter::RootNote);
        assert_eq!(pending.value, 72.0);
    });
}
