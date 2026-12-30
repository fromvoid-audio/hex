//! Device graphs follow live modulation with real rendered audio samples.
use super::*;
use hex_lattice_contract::DeviceTypeId;

/// A device playing with an LFO on one parameter.
struct Playing {
    fixture: crate::editor::worker_ui_fixture::WorkerUiFixture,
    editor: gpui::Entity<EditorView>,
    visual: gpui::VisualTestContext,
    device: DeviceId,
    source: ModulationSourceId,
}

impl Playing {
    /// `prepare` picks the panel page.
    fn new(
        cx: &mut gpui::TestAppContext,
        class: NativeDeviceClass,
        state: NativeDeviceState,
        parameter: ParameterId,
        prepare: impl FnOnce(&mut EditorView, DeviceId),
    ) -> Self {
        cx.update(crate::editor::bind_editor_keys);
        let slot = if class == NativeDeviceClass::Effect {
            hex_project::TrackDeviceSlot::Effect
        } else {
            hex_project::TrackDeviceSlot::Instrument
        };
        let sampler = hex_engine::is_empty_sampler_state_on_control(&state);
        let insert = Command::from(hex_project::TrackCommand::InsertTrackWithDevice {
            name: "modulated".into(),
            before_track: None,
            slot,
            state,
        });
        let mut fixture = crate::editor::worker_ui_fixture::open_with_section_support(
            cx,
            vec![insert],
            false,
            true,
        );
        let editor = fixture.editor.clone();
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
        let wave = sampler.then(|| {
            let wave = crate::test_temp::TestTempFile::new("live-shape", "wav");
            crate::test_temp::write_silent_pcm16_wav(wave.path(), 48_000);
            wave
        });
        if let Some(wave) = &wave {
            let revision = editor.update(cx, |view, _| {
                let state = std::sync::Arc::clone(view.state.as_ref().unwrap());
                let track = &state.project.tracks()[0];
                let empty = track.instrument().unwrap();
                assert!(view.enqueue(Request::LoadFirstSampler {
                    request_id: 1,
                    project_generation: view.project_generation,
                    revision: state.revision,
                    target: hex_session::service::SamplerLoadTarget::Track {
                        track: track.id(),
                        slot: hex_session::service::SamplerLoadSlot::Existing {
                            device: empty.id(),
                            expected_state: empty.state().clone(),
                        },
                    },
                    path: wave.path().to_path_buf(),
                    cancel: Default::default(),
                }));
                state.revision
            });
            settle(cx, revision);
        }
        let (track, device) = editor.read_with(cx, |view, _| {
            let track = &view.state.as_ref().unwrap().project.tracks()[0];
            let device = match class {
                NativeDeviceClass::Effect => &track.devices()[0],
                _ => track.instrument().unwrap(),
            };
            (track.id(), device.id())
        });
        let mut edit = |cx: &mut gpui::TestAppContext, change| {
            let revision = editor.update(cx, |view, _| {
                let revision = view.state.as_ref().unwrap().revision;
                submit(view, view.project_generation, revision, device, change);
                revision
            });
            settle(cx, revision);
        };
        edit(cx, Edit::Add(SourceChoice::builtin(SourceKind::Lfo)));
        let source = editor.read_with(cx, |view, _| {
            let project = &view.state.as_ref().unwrap().project;
            project.device(device).unwrap().modulation().sources()[0].id
        });
        edit(
            cx,
            Edit::Map(
                MappingOutput::main(source),
                MappingTarget::Device(parameter),
                0.9,
            ),
        );
        let visual = gpui::VisualTestContext::from_window(fixture.handle, cx);
        editor.update(cx, |view, cx| {
            view.selected_track = Some(track);
            view.device_panel.active = true;
            view.audio_detail.clip_view_open = true;
            cx.notify();
        });
        // Selecting a track resets its pages, so pick one after that.
        cx.run_until_parked();
        editor.update(cx, |view, cx| {
            prepare(view, device);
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
        Self {
            fixture,
            editor,
            visual,
            device,
            source,
        }
    }

    /// Play on a little, then run one display tick and draw.
    fn tick(&mut self) {
        for _ in 0..4 {
            self.fixture.backend.render(&mut [[0.0; 2]; 512]).unwrap();
        }
        self.editor.update(&mut self.visual, |view, cx| {
            super::super::super::tick_hovered_meter_isolated(view, cx);
        });
        self.visual.update(|window, cx| window.draw(cx).clear());
    }
}

/// Modulate one parameter of `state`, play, and return the live overlay after
/// each of two ticks along with the graph's own node position.
fn live_nodes(
    cx: &mut gpui::TestAppContext,
    highlights: bool,
    state: NativeDeviceState,
    parameter: ParameterId,
    node: u32,
    graph: impl Fn(&EditorView, DeviceId) -> gpui::Entity<hex_widgets::ResponseGraph>,
) -> ([[f32; 2]; 2], [f32; 2]) {
    let mut playing = Playing::new(cx, NativeDeviceClass::Effect, state, parameter, |_, _| {});
    let device = playing.device;
    let graph = playing.editor.read_with(cx, |view, _| graph(view, device));
    let mut tick = || {
        playing.tick();
        graph.read_with(&playing.visual, |graph, _| {
            let live = graph.live().expect("live response");
            assert_eq!(live.nodes.len(), 1);
            assert_eq!(live.nodes[0].id, node);
            live.nodes[0].position
        })
    };
    let live = [tick(), tick()];
    let Playing {
        fixture,
        editor,
        mut visual,
        source,
        ..
    } = playing;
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
    if highlights {
        assert!(highlighted(&mut visual).is_empty());
        select(&mut visual, Some((device, MappingOutput::main(source))));
        assert_eq!(highlighted(&mut visual), [node]);
        select(&mut visual, None);
        assert!(highlighted(&mut visual).is_empty());
    }
    let own = graph.read_with(cx, |graph, _| graph.node_position(node).unwrap());
    fixture.finish(cx);
    (live, own)
}

#[gpui::test]
fn wave_bank_display_follows_committed_audio(cx: &mut gpui::TestAppContext) {
    use crate::editor::device_panel::wave_bank_panel;
    let class = NativeDeviceClass::Effect;
    let mut playing = Playing::new(
        cx,
        class,
        default_state(class, hex_devices::wave_bank::TYPE_ID),
        ParameterId::from_static(6),
        |_, _| {},
    );
    let mut readings = Vec::new();
    wave_bank_panel::DRAWN.take();
    for _ in 0..24 {
        playing.tick();
        if let Some((device, levels)) = wave_bank_panel::DRAWN.take() {
            assert_eq!(device, playing.device);
            if !readings.contains(&levels) {
                readings.push(levels);
            }
            if readings.len() == 2 {
                break;
            }
        }
    }
    assert_eq!(readings.len(), 2, "distinct rendered live gain curves");
    playing.fixture.finish(cx);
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
        true,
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
fn eq_nodes_move_with_modulated_frequency(cx: &mut gpui::TestAppContext) {
    use hex_devices::eq::test_support::{banded_state, frequency};
    let (live, own) = live_nodes(
        cx,
        true,
        banded_state(),
        frequency(0, 2),
        3,
        |view, device| view.device_panel.eq_panels[&device].graph(),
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
    // Positive peaks at the old 50% depth (+42 dB) would both clip at
    // the mixer ceiling. Keep the two gain readings inside the fader.
    let amount = match target {
        MappingTarget::Mixer(
            MixerModulationTarget::MainGain | MixerModulationTarget::TrackGain(_),
        ) => -10. / hex_engine::GAIN_DEPTH_DB,
        _ => 0.5,
    };
    edit(cx, Edit::Map(MappingOutput::main(source), target, amount));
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

fn default_state(class: NativeDeviceClass, type_id: DeviceTypeId) -> NativeDeviceState {
    hex_engine::default_native_device_state_for_class(class, type_id).unwrap()
}

/// Modulate `parameter` and play for up to a second, until `expected` displays
/// have shown a modulated shape in at least `forms` forms. The shape of the
/// settings stays.
fn assert_displays_follow(
    cx: &mut gpui::TestAppContext,
    class: NativeDeviceClass,
    state: NativeDeviceState,
    parameter: ParameterId,
    (expected, forms): (usize, usize),
    prepare: impl FnOnce(&mut EditorView, DeviceId),
) {
    live_shape::tests::clear();
    let mut playing = Playing::new(cx, class, state, parameter, prepare);
    let mut shown = false;
    let mut moving = 0;
    for _ in 0..24 {
        playing.tick();
        shown |= playing
            .visual
            .debug_bounds("modulation-live-shape")
            .is_some();
        moving = live_shape::tests::moving(playing.device, forms);
        if shown && moving == expected {
            break;
        }
    }
    assert!(shown, "{parameter:?} is on screen");
    assert_eq!(moving, expected, "displays that follow {parameter:?}");
    playing.fixture.finish(cx);
}

macro_rules! effect_displays {
    ($($name:ident: $type_id:expr, $parameter:expr, $count:expr;)*) => {$(
        #[gpui::test]
        fn $name(cx: &mut gpui::TestAppContext) {
            let class = NativeDeviceClass::Effect;
            let state = default_state(class, $type_id);
            let parameter: ParameterId = $parameter;
            assert_displays_follow(cx, class, state, parameter, ($count, 2), |_, _| {});
        }
    )*};
}

effect_displays! {
    chorus_width_moves_the_right_voices: hex_devices::chorus::CHORUS_TYPE_ID, hex_devices::chorus::parameter::STEREO_WIDTH, 2;
    fray_width_moves_the_band: hex_devices::erosion::EROSION_TYPE_ID, hex_devices::erosion::parameter::WIDTH, 1;
    phaser_center_moves_the_sweep: hex_devices::phaser_flanger::PHASER_FLANGER_TYPE_ID, hex_devices::phaser_flanger::parameter::CENTER_FREQ, 1;
    three_band_mid_moves_the_marker: hex_devices::eq_three::EQ_THREE_TYPE_ID, hex_devices::eq_three::parameter::MID_FREQ, 1;
    crush_steps_follow: hex_devices::redux::REDUX_TYPE_ID, hex_devices::redux::parameter::RATE, 1;
    filter_delay_repeats_follow: hex_devices::filter_delay::FILTER_DELAY_TYPE_ID, hex_devices::filter_delay::parameter::L_TIME_MS, 1;
    filter_delay_band_follows: hex_devices::filter_delay::FILTER_DELAY_TYPE_ID, hex_devices::filter_delay::parameter::R_FILTER_FREQ, 1;
    saturator_curve_follows: hex_devices::saturator::SATURATOR_TYPE_ID, ParameterId::from_static(1), 1;
    auto_pan_waves_follow: hex_devices::auto_pan::AUTO_PAN_TYPE_ID, hex_devices::auto_pan::parameter::AMOUNT, 2;
    shifter_waves_follow: hex_devices::shifter::SHIFTER_TYPE_ID, hex_devices::shifter::parameter::LFO_AMOUNT, 1;
    kiln_stage_follows: hex_devices::kiln::KILN_TYPE_ID, ParameterId::from_static(16), 1;
    filter_curve_follows: hex_devices::filter::TYPE_ID, hex_devices::filter::parameter::CUTOFF, 1;
    rattle_diamonds_follow: hex_devices::rattle::RATTLE_TYPE_ID, ParameterId::from_static(1), 1;
    compressor_curve_follows: hex_devices::compressor::COMPRESSOR_TYPE_ID, ParameterId::from_static(1), 1;
    gate_floor_follows_in_both_displays: hex_devices::gate::GATE_TYPE_ID, ParameterId::from_static(3), 2;
}

#[gpui::test]
fn compressor_threshold_follows_in_other_views(cx: &mut gpui::TestAppContext) {
    use super::super::super::compressor_panel::display::Mode;
    let class = NativeDeviceClass::Effect;
    for (mode, parameter) in [(Mode::Activity, 1), (Mode::Meters, 1), (Mode::Meters, 6)] {
        let state = default_state(class, hex_devices::compressor::COMPRESSOR_TYPE_ID);
        let parameter = ParameterId::from_static(parameter);
        assert_displays_follow(cx, class, state, parameter, (1, 2), |view, device| {
            view.device_panel.compressor_modes.insert(device, mode);
        });
    }
}

/// The default state with one parameter set.
fn state_with(
    class: NativeDeviceClass,
    type_id: DeviceTypeId,
    parameter: ParameterId,
    value: ParameterValue,
) -> NativeDeviceState {
    let state = default_state(class, type_id);
    hex_engine::patch_native_device_parameter_for_class(class, &state, parameter, value).unwrap()
}

#[gpui::test]
fn reverb_decay_flattens_while_frozen(cx: &mut gpui::TestAppContext) {
    let class = NativeDeviceClass::Effect;
    let state = default_state(class, hex_devices::reverb::REVERB_TYPE_ID);
    let freeze = hex_devices::reverb::parameter::FREEZE;
    assert_displays_follow(cx, class, state, freeze, (1, 1), |_, _| {});
}

/// Modulate `parameter`, play, and expect the graph's live response to move
/// while its own node stays.
fn assert_graph_follows(
    cx: &mut gpui::TestAppContext,
    class: NativeDeviceClass,
    state: NativeDeviceState,
    parameter: ParameterId,
    prepare: impl FnOnce(&mut EditorView, DeviceId),
    graph: impl Fn(&EditorView, DeviceId) -> gpui::Entity<hex_widgets::ResponseGraph>,
) {
    let mut playing = Playing::new(cx, class, state, parameter, prepare);
    let device = playing.device;
    let graph = playing.editor.read_with(cx, |view, _| graph(view, device));
    let mut tick = || {
        playing.tick();
        graph.read_with(&playing.visual, |graph, _| {
            let own = graph.node_position(1).unwrap();
            (graph.live().expect("live response").primary.clone(), own)
        })
    };
    let (first, second) = (tick(), tick());
    assert_ne!(first.0, second.0, "the response moves");
    assert_eq!(first.1, second.1, "the setting itself stays put");
    playing.fixture.finish(cx);
}

#[gpui::test]
fn overdrive_filter_follows(cx: &mut gpui::TestAppContext) {
    assert_graph_follows(
        cx,
        NativeDeviceClass::Effect,
        default_state(
            NativeDeviceClass::Effect,
            hex_devices::overdrive::OVERDRIVE_TYPE_ID,
        ),
        ParameterId::from_static(1),
        |_, _| {},
        overdrive_panel::graph_for_test,
    );
}

#[gpui::test]
fn overdrive_width_moves_vertically_and_highlights_the_mapped_point(cx: &mut gpui::TestAppContext) {
    use hex_devices::overdrive::{OVERDRIVE_TYPE_ID, parameter::BANDWIDTH};
    let (live, own) = live_nodes(
        cx,
        true,
        default_state(NativeDeviceClass::Effect, OVERDRIVE_TYPE_ID),
        BANDWIDTH,
        1,
        overdrive_panel::graph_for_test,
    );
    assert_ne!(live[0][1], live[1][1]);
    assert_eq!([live[0][0], live[1][0]], [own[0]; 2]);
}

fn operator_page(page: operator_panel::OperatorPage) -> impl FnOnce(&mut EditorView, DeviceId) {
    move |view, device| {
        let panel = view.device_panel.operator_pages.entry(device).or_default();
        panel.page = page;
    }
}

#[gpui::test]
fn operator_filter_follows(cx: &mut gpui::TestAppContext) {
    assert_graph_follows(
        cx,
        NativeDeviceClass::Instrument,
        state_with(
            NativeDeviceClass::Instrument,
            hex_devices::operator_state::OPERATOR_TYPE_ID,
            ParameterId::from_static(20_001),
            ParameterValue::Bool(true),
        ),
        ParameterId::from_static(20_005),
        operator_page(operator_panel::OperatorPage::Filter),
        |view, device| operator_panel::filter_response::graph_for_test(view, device).unwrap(),
    );
}

#[gpui::test]
fn operator_envelope_follows(cx: &mut gpui::TestAppContext) {
    assert_graph_follows(
        cx,
        NativeDeviceClass::Instrument,
        default_state(
            NativeDeviceClass::Instrument,
            hex_devices::operator_state::OPERATOR_TYPE_ID,
        ),
        ParameterId::from_static(33 + 3),
        operator_page(operator_panel::OperatorPage::Envelope),
        |view, device| operator_panel::envelope::graph_for_test(view, device, 0),
    );
}

#[gpui::test]
fn operator_lfo_wave_follows(cx: &mut gpui::TestAppContext) {
    let class = NativeDeviceClass::Instrument;
    let state = default_state(class, hex_devices::operator_state::OPERATOR_TYPE_ID);
    let page = operator_page(operator_panel::OperatorPage::Lfo);
    assert_displays_follow(cx, class, state, ParameterId::from_static(87), (1, 2), page);
}

#[gpui::test]
fn wavetable_displays_follow(cx: &mut gpui::TestAppContext) {
    use hex_devices::wavetable as wt;
    use wavetable_panel::Page;
    let class = NativeDeviceClass::Instrument;
    for (page, parameter) in [
        (Page::Oscillators, wt::TABLE_POSITION),
        (Page::Filters, wt::F1_CUTOFF),
        (Page::Envelopes, wt::ENVELOPES[0][2]),
        (Page::Matrix, wt::LFOS[0][3]),
    ] {
        let state = default_state(class, wt::WAVETABLE_TYPE_ID);
        assert_displays_follow(cx, class, state, parameter, (1, 2), |view, device| {
            view.device_panel.wavetable_page = Some((device, page));
        });
    }
}

#[gpui::test]
fn wavetable_voices_follow(cx: &mut gpui::TestAppContext) {
    use hex_devices::wavetable as wt;
    let class = NativeDeviceClass::Instrument;
    let unison = ParameterValue::Choice(1);
    let state = state_with(class, wt::WAVETABLE_TYPE_ID, wt::UNISON, unison);
    assert_displays_follow(cx, class, state, wt::WIDTH, (1, 2), |view, device| {
        view.device_panel.wavetable_page = Some((device, wavetable_panel::Page::Voices));
    });
}

#[gpui::test]
fn dyadra_envelope_follows(cx: &mut gpui::TestAppContext) {
    let class = NativeDeviceClass::Instrument;
    let state = default_state(class, hex_devices::dyadra::TYPE_ID);
    let attack = ParameterId::from_static(11);
    assert_displays_follow(cx, class, state, attack, (1, 2), |view, device| {
        view.device_panel.dyadra = Some((device, dyadra_panel::Selection::envelopes()));
    });
}

#[gpui::test]
fn sampler_region_and_envelope_follow(cx: &mut gpui::TestAppContext) {
    use hex_devices::sampler::catalog;
    let class = NativeDeviceClass::Instrument;
    // A modulated trim moves the region edges and the contour anchored to them.
    for (parameter, moving) in [(catalog::SAMPLE_START, 2), (catalog::SUSTAIN, 1)] {
        let state = default_state(class, DeviceTypeId::from_static("hex.instrument.sampler"));
        assert_displays_follow(cx, class, state, parameter, (moving, 2), |_, _| {});
    }
}
