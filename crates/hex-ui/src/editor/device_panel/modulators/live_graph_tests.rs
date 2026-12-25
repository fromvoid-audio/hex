//! Device graphs follow live modulation with real rendered audio samples.
use super::*;

/// Modulate one parameter of `state` with an LFO, play, and return the live
/// overlay after each of two ticks along with the graph's own node position.
fn live_nodes(
    cx: &mut gpui::TestAppContext,
    state: NativeDeviceState,
    parameter: ParameterId,
    node: u32,
    graph: impl Fn(&EditorView, DeviceId) -> gpui::Entity<hex_widgets::ResponseGraph>,
) -> ([[f32; 2]; 2], [f32; 2]) {
    cx.update(crate::editor::bind_editor_keys);
    let insert = Command::from(hex_project::TrackCommand::InsertTrackWithDevice {
        name: "modulated".into(),
        before_track: None,
        slot: hex_project::TrackDeviceSlot::Effect,
        state,
    });
    let mut fixture =
        crate::editor::worker_ui_fixture::open_with_section_support(cx, vec![insert], false, true);
    let editor = fixture.editor.clone();
    let (track, device) = editor.read_with(cx, |view, _| {
        let track = &view.state.as_ref().unwrap().project.tracks()[0];
        (track.id(), track.devices()[0].id())
    });
    let bank = |view: &EditorView| {
        let project = &view.state.as_ref().unwrap().project;
        project.device(device).unwrap().modulation().clone()
    };
    let mut edit = |cx: &mut gpui::TestAppContext, change| {
        let revision = editor.update(cx, |view, _| {
            let revision = view.state.as_ref().unwrap().revision;
            submit(view, view.project_generation, revision, device, change);
            revision
        });
        let deadline = crate::test_wait::hang_deadline();
        while !editor.update(cx, |view, cx| {
            view.tick(cx);
            assert!(view.error.is_none(), "{:?}", view.error);
            view.applied_project_revision()
                .is_some_and(|applied| applied > revision)
        }) {
            fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
            assert!(std::time::Instant::now() < deadline);
        }
    };
    edit(cx, Edit::Add(SourceChoice::builtin(SourceKind::Lfo)));
    let source = editor.read_with(cx, |view, _| bank(view).sources()[0].id);
    edit(
        cx,
        Edit::Map(
            MappingOutput::main(source),
            MappingTarget::Device(parameter),
            0.5,
        ),
    );
    let mut visual = gpui::VisualTestContext::from_window(fixture.handle, cx);
    editor.update(cx, |view, cx| {
        view.selected_track = Some(track);
        view.device_panel.active = true;
        view.audio_detail.clip_view_open = true;
        view.toggle_play();
        cx.notify();
    });
    let deadline = crate::test_wait::hang_deadline();
    while !fixture.backend.status().unwrap().playing.load(Acquire) {
        fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
        editor.update(cx, |view, cx| {
            view.tick(cx);
        });
        assert!(std::time::Instant::now() < deadline);
    }
    visual.run_until_parked();
    let graph = editor.read_with(cx, |view, _| graph(view, device));
    let mut tick = || {
        for _ in 0..4 {
            fixture.backend.render(&mut [[0.0; 2]; 512]).unwrap();
        }
        editor.update(&mut visual, |view, cx| {
            super::super::super::tick_hovered_meter_isolated(view, cx);
        });
        visual.update(|window, cx| window.draw(cx).clear());
        graph.read_with(&visual, |graph, _| {
            let live = graph.live().expect("live response");
            assert_eq!(live.nodes.len(), 1);
            assert_eq!(live.nodes[0].id, node);
            live.nodes[0].position
        })
    };
    let live = [tick(), tick()];
    let highlighted = |cx: &mut gpui::VisualTestContext| {
        cx.run_until_parked();
        graph.read_with(cx, |graph, _| graph.highlighted_nodes().to_vec())
    };
    let select = |cx: &mut gpui::VisualTestContext, source| {
        editor.update(cx, |view, cx| {
            view.device_panel.mapping_source = source;
            cx.notify();
        });
    };
    assert!(highlighted(&mut visual).is_empty());
    select(&mut visual, Some((device, MappingOutput::main(source))));
    assert_eq!(highlighted(&mut visual), [node]);
    select(&mut visual, None);
    assert!(highlighted(&mut visual).is_empty());
    let own = graph.read_with(cx, |graph, _| graph.node_position(node).unwrap());
    fixture.finish(cx);
    (live, own)
}

#[gpui::test]
fn eq_nodes_move_with_modulated_gain(cx: &mut gpui::TestAppContext) {
    use hex_devices::eq::{EqState, Node, NodeId, NodeParameter};
    let id = NodeId::new(1).unwrap();
    let mut state = EqState::default();
    state.nodes.clear();
    state.add(Node::new(id, 1_000.0, 0.0, 0).unwrap()).unwrap();
    let (live, own) = live_nodes(
        cx,
        state.encode().unwrap(),
        id.parameter(NodeParameter::Gain).unwrap(),
        id.value(),
        |view, device| view.device_panel.eq_panels[&device].graph(),
    );
    assert_ne!(live[0][1], live[1][1]);
    assert_eq!([live[0][0], live[1][0]], [own[0]; 2]);
    assert!((own[1] - 0.5).abs() < 1e-6, "the setting itself stays put");
}

#[gpui::test]
fn eq8_nodes_move_with_modulated_frequency(cx: &mut gpui::TestAppContext) {
    let state = hex_engine::default_native_device_state(hex_devices::eq8::EQ8_TYPE_ID).unwrap();
    let (live, own) = live_nodes(
        cx,
        state,
        ParameterId::from_static(2 * 5 + 2 + 1),
        2,
        |view, device| view.device_panel.eq8_graphs[&device].entity.clone(),
    );
    assert_ne!(live[0][0], live[1][0]);
    assert_eq!([live[0][1], live[1][1]], [own[1]; 2]);
}

/// Map an LFO to `target` of a two-device track, play and stop. The marker
/// must move while playing, vanish on stop and never create an edit.
fn assert_marker_follows(
    cx: &mut gpui::TestAppContext,
    target: impl Fn(&hex_project::Project) -> MappingTarget,
) {
    cx.update(crate::editor::bind_editor_keys);
    let utility =
        || hex_engine::default_native_device_state(hex_devices::utility::UTILITY_TYPE_ID).unwrap();
    let insert = Command::from(hex_project::TrackCommand::InsertTrackWithDevice {
        name: "modulated".into(),
        before_track: None,
        slot: hex_project::TrackDeviceSlot::Effect,
        state: utility(),
    });
    let mut fixture =
        crate::editor::worker_ui_fixture::open_with_section_support(cx, vec![insert], false, true);
    let editor = fixture.editor.clone();
    let project = |view: &EditorView| view.state.as_ref().unwrap().project.clone();
    let (track, host) = editor.read_with(cx, |view, _| {
        let project = project(view);
        let track = &project.tracks()[0];
        (track.id(), track.devices()[0].id())
    });
    let mut settle = |cx: &mut gpui::TestAppContext, revision: u64| {
        let deadline = crate::test_wait::hang_deadline();
        while !editor.update(cx, |view, cx| {
            view.tick(cx);
            assert!(view.error.is_none(), "{:?}", view.error);
            view.applied_project_revision()
                .is_some_and(|applied| applied > revision)
        }) {
            fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
            assert!(std::time::Instant::now() < deadline);
        }
    };
    let revision = |view: &EditorView| view.state.as_ref().unwrap().revision;
    let before = editor.update(cx, |view, _| {
        let before = revision(view);
        assert!(view.enqueue(Request::Edit(Command::from(
            hex_project::DeviceCommand::InsertDevice {
                track,
                before: None,
                state: utility(),
            },
        ))));
        before
    });
    settle(cx, before);
    let mut edit = |cx: &mut gpui::TestAppContext, change| {
        let before = editor.update(cx, |view, _| {
            let before = revision(view);
            submit(view, view.project_generation, before, host, change);
            before
        });
        settle(cx, before);
    };
    edit(cx, Edit::Add(SourceChoice::builtin(SourceKind::Lfo)));
    let (source, target) = editor.read_with(cx, |view, _| {
        let project = project(view);
        let source = project.device(host).unwrap().modulation().sources()[0].id;
        (source, target(&project))
    });
    edit(cx, Edit::Map(MappingOutput::main(source), target, 0.5));
    let mut visual = gpui::VisualTestContext::from_window(fixture.handle, cx);
    // The app's window keeps live overlays mounted between editor redraws.
    visual.update(|window, cx| {
        let editor = editor.clone();
        window.replace_root(cx, move |_, cx| {
            crate::editor::playback_subviews::EditorWindowRoot::new(editor, cx)
        });
    });
    let mapped = editor.update(cx, |view, cx| {
        view.selected_track = Some(track);
        view.device_panel.active = true;
        view.audio_detail.clip_view_open = true;
        view.toggle_play();
        cx.notify();
        revision(view)
    });
    let mut run = |playing: bool| {
        let deadline = crate::test_wait::hang_deadline();
        while fixture.backend.status().unwrap().playing.load(Acquire) != playing {
            fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
            editor.update(&mut visual, |view, cx| view.tick(cx));
            assert!(std::time::Instant::now() < deadline);
        }
        for _ in 0..4 {
            fixture.backend.render(&mut [[0.0; 2]; 512]).unwrap();
        }
        editor.update(&mut visual, |view, cx| {
            super::super::super::tick_hovered_meter_isolated(view, cx);
        });
        visual.run_until_parked();
        visual.update(|window, cx| window.draw(cx).clear());
        visual.debug_bounds("modulation-live-marker")
    };
    let first = run(true).expect("marker while playing");
    assert_ne!(first, run(true).expect("marker while playing"));
    editor.update(cx, |view, _| {
        view.toggle_play();
    });
    assert_eq!(run(false), None);
    assert_eq!(editor.read_with(cx, |view, _| revision(view)), mapped);
    fixture.finish(cx);
}

#[gpui::test]
fn track_gain_follows_modulation(cx: &mut gpui::TestAppContext) {
    assert_marker_follows(cx, |project| {
        MappingTarget::Mixer(MixerModulationTarget::TrackGain(project.tracks()[0].id()))
    });
}

#[gpui::test]
fn track_pan_follows_modulation(cx: &mut gpui::TestAppContext) {
    assert_marker_follows(cx, |project| {
        MappingTarget::Mixer(MixerModulationTarget::TrackPan(project.tracks()[0].id()))
    });
}

#[gpui::test]
fn main_gain_follows_modulation(cx: &mut gpui::TestAppContext) {
    assert_marker_follows(cx, |_| {
        MappingTarget::Mixer(MixerModulationTarget::MainGain)
    });
}

#[gpui::test]
fn a_control_follows_a_modulator_on_another_device(cx: &mut gpui::TestAppContext) {
    assert_marker_follows(cx, |project| {
        let peer = project.tracks()[0].devices()[1].id();
        MappingTarget::PeerDevice(peer, hex_devices::utility::parameter::GAIN)
    });
}
