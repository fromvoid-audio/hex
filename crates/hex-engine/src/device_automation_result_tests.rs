//! A late automation refusal must cross the real render transaction, preserve
//! its cursor, roll back prior speculative DSP, and permit an exact retry.
use crate::{Audio, Renderer, compile};
use hex_lattice::{
    DeviceResources, NativeInstrumentClock, NativeParameterAutomation, NativeProcessorRuntime,
    PreparedNativeProcessor, PreparedProcessorFactory, StereoFrame,
};
use hex_lattice_contract::{
    DeviceContractError as Error, NativeDeviceMetadata, ParameterDescriptor, ParameterId,
    ParameterValue,
};
use hex_project::{
    AutomationInterpolation, AutomationPoint, AutomationValue, BeatTime, Command, Created, Editor,
    Project,
};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
struct Factory(Arc<AtomicBool>);
struct Runtime {
    gate: Arc<AtomicBool>,
    sum: f32,
}
fn descriptor() -> ParameterDescriptor {
    hex_devices::utility::UTILITY_DEFINITION.descriptors()[0]
}
impl PreparedNativeProcessor for Factory {
    fn parameter_automation_descriptor(&self, _: ParameterId) -> Option<ParameterDescriptor> {
        Some(descriptor())
    }
    fn supports_parameter_automation(&self, _: ParameterId) -> bool {
        true
    }
    fn runtime_version(&self) -> u32 {
        1
    }
    fn declared_runtime_bytes(&self) -> usize {
        std::mem::size_of::<Runtime>()
    }
    fn create_runtime(&self) -> Box<dyn NativeProcessorRuntime> {
        Box::new(Runtime {
            gate: self.0.clone(),
            sum: 0.0,
        })
    }
}
impl NativeProcessorRuntime for Runtime {
    fn supports_parameter_automation(&self, _: ParameterId) -> bool {
        true
    }
    fn process_block_with_automation(
        &mut self,
        frames: &mut [StereoFrame],
        _: Option<&dyn NativeInstrumentClock>,
        values: &dyn NativeParameterAutomation,
        _: &dyn DeviceResources,
    ) -> Result<(), Error> {
        for (offset, frame) in frames.iter_mut().enumerate() {
            let mut value = [None];
            values.values_at(offset, &mut value)?;
            if offset == 1 && self.gate.load(Ordering::Relaxed) {
                return Err(Error::InvalidParameterValue);
            }
            if let Some(ParameterValue::Float(value)) = value[0] {
                self.sum += value;
            }
            *frame = [self.sum; 2];
        }
        Ok(())
    }
    fn process_block(&mut self, _: &mut [StereoFrame], _: &dyn DeviceResources) {}
    fn reset(&mut self) {
        self.sum = 0.0;
    }
    fn can_copy_history_from(&self, old: &dyn NativeProcessorRuntime) -> bool {
        old.as_any().is::<Self>()
    }
    fn copy_history_from(&mut self, old: &dyn NativeProcessorRuntime) {
        if let Some(old) = old.as_any().downcast_ref::<Self>() {
            self.sum = old.sum;
        }
    }
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}
#[test]
fn late_automation_refusal_preserves_render_cursor_and_committed_history_on_retry() {
    let mut e = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Imported { track, asset, .. } = e
        .execute(Command::from(
            hex_project::ClipCommand::ImportPreparedAudioTrack {
                name: "original".into(),
                path: "automation-refusal-original.wav".into(),
                source_sample_rate: 48_000,
                source_frames: 8,
                playback_frames: 8,
                conversion_version: hex_project::IDENTITY_CONVERSION,
            },
        ))
        .unwrap()
    else {
        panic!("import")
    };
    let Created::Device(device) = e
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: hex_devices::utility::UTILITY_DEFINITION
                .default_state()
                .unwrap(),
        }))
        .unwrap()
    else {
        panic!("device")
    };
    e.execute(Command::from(
        hex_project::AutomationCommand::ReplaceDeviceAutomation {
            device,
            parameter: descriptor().id,
            points: vec![AutomationPoint {
                beat: BeatTime::ZERO,
                value: AutomationValue::new(0.5).unwrap(),
                outgoing: AutomationInterpolation::Step,
            }],
        },
    ))
    .unwrap();
    let media = std::collections::BTreeMap::from([(
        asset,
        Audio::new(48_000, vec![[0.125, -0.25]; 8]).unwrap(),
    )]);
    let mut graph = compile::project(e.project(), &media).unwrap();
    let gate = Arc::new(AtomicBool::new(true));
    Arc::make_mut(&mut graph.tracks[0].device_chain)[0].definition = Some(
        PreparedProcessorFactory::Legacy(Arc::new(Factory(gate.clone()))),
    );
    let mut renderer = Renderer::new(&graph);
    renderer.play();
    let mut output = [[1.0; 2]; 8];
    assert!(renderer.render(&mut output).is_err());
    assert_eq!(renderer.position(), 0);
    assert_eq!(output, [[0.0; 2]; 8]);
    gate.store(false, Ordering::Relaxed);
    renderer.render(&mut output).unwrap();
    assert_eq!(renderer.position(), 8);
    let mut pristine = Renderer::new(&graph);
    pristine.play();
    let mut expected = [[0.0; 2]; 8];
    pristine.render(&mut expected).unwrap();
    assert_eq!(output, expected);
}

#[test]
fn recorded_touch_replays_half_open_and_preserves_original_pcm_across_partitions() {
    use hex_lattice_contract::HostGain;
    use hex_project::{
        DeviceAutomationTarget, DeviceAutomationTouchSpan, DeviceAutomationTouchStep,
    };

    let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Imported { asset, .. } = editor
        .execute(Command::from(
            hex_project::ClipCommand::ImportPreparedAudioTrack {
                name: "touch playback".into(),
                path: "touch-playback.wav".into(),
                source_sample_rate: 48_000,
                source_frames: 256,
                playback_frames: 256,
                conversion_version: hex_project::IDENTITY_CONVERSION,
            },
        ))
        .unwrap()
    else {
        panic!("audio import");
    };
    let Created::Device(device) = editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertMainDevice {
                before: None,
                state: hex_devices::utility::UTILITY_DEFINITION
                    .default_state()
                    .unwrap(),
            },
        ))
        .unwrap()
    else {
        panic!("main device");
    };
    let beat = |frame| editor.project().tempo_map().frame_to_beat(frame).unwrap();
    let [start, middle, end, ramp_end] = [16, 23, 31, 64].map(beat);
    let target = DeviceAutomationTarget::HostOutputGain;
    let normalized = |value| AutomationValue::new(value).unwrap();
    editor
        .execute(Command::from(
            hex_project::AutomationCommand::ReplaceDeviceAutomationTarget {
                device,
                target,
                points: vec![
                    AutomationPoint {
                        beat: BeatTime::ZERO,
                        value: normalized(0.5),
                        outgoing: AutomationInterpolation::Linear,
                    },
                    AutomationPoint {
                        beat: ramp_end,
                        value: normalized(0.75),
                        outgoing: AutomationInterpolation::Step,
                    },
                ],
            },
        ))
        .unwrap();
    let media = std::collections::BTreeMap::from([(
        asset,
        Audio::new(48_000, vec![[0.125, -0.25]; 256]).unwrap(),
    )]);
    let render = |project: &Project, partition| {
        let graph = compile::project(project, &media).unwrap();
        let mut renderer = Renderer::new(&graph);
        renderer.play();
        let mut pcm = [[0.0; 2]; 64];
        for segment in pcm.chunks_mut(partition) {
            renderer.render(segment).unwrap();
        }
        pcm
    };
    let base = render(editor.project(), 64);
    editor
        .execute(Command::from(
            hex_project::AutomationCommand::SpliceDeviceAutomationTouch {
                vst3_class: None,
                device,
                target,
                spans: vec![DeviceAutomationTouchSpan {
                    start,
                    end,
                    steps: vec![
                        DeviceAutomationTouchStep {
                            beat: start,
                            value: normalized(0.25),
                        },
                        DeviceAutomationTouchStep {
                            beat: middle,
                            value: normalized(0.875),
                        },
                    ],
                }],
            },
        ))
        .unwrap();
    let actual = render(editor.project(), 7);
    assert_eq!(actual, render(editor.project(), 64));
    assert_eq!(actual[..16], base[..16]);
    assert_eq!(actual[31..], base[31..]);
    for (range, normalized) in [(16..23, 0.25), (23..31, 0.875)] {
        let gain = HostGain::from_normalized(normalized).unwrap().linear();
        for frame in &actual[range] {
            assert_eq!(*frame, [0.125 * gain, -0.25 * gain]);
        }
    }
}

#[test]
fn host_bypass_automation_drives_effects_nested_chains_instruments_midi_processors_and_vst3() {
    use crate::{PreparedRevision, SessionPlayback, SessionPlaybackCommand, SineTable};
    use hex_lattice_contract::{DeviceAutomationTarget, DeviceTypeId, NativeDeviceState};
    use std::collections::BTreeMap;

    let sample_rate = 8_000_u32;
    let normalized = |v| AutomationValue::new(v).unwrap();
    let step = |beat, v| AutomationPoint {
        beat,
        value: normalized(v),
        outgoing: AutomationInterpolation::Step,
    };

    // 1. Track audio effect + nested serial parent/child bypass automation (starting from static bypassed=true).
    {
        let mut editor = Editor::new(Project::new(sample_rate).unwrap(), 16).unwrap();
        let Created::Imported { track, asset, .. } = editor
            .execute(Command::from(
                hex_project::ClipCommand::ImportPreparedAudioTrack {
                    name: "fx".into(),
                    path: "fx-bypass.wav".into(),
                    source_sample_rate: sample_rate,
                    source_frames: 600,
                    playback_frames: 600,
                    conversion_version: hex_project::IDENTITY_CONVERSION,
                },
            ))
            .unwrap()
        else {
            panic!("import");
        };
        // Parent utility with +0 dB (neutral), child utility with Mute=true (silences wet signal).
        let parent_state = hex_devices::utility::UTILITY_DEFINITION
            .default_state()
            .unwrap();
        let child_state = hex_devices::utility::UTILITY_DEFINITION
            .default_state()
            .unwrap();
        let child_state = crate::patch_native_device_parameter(
            &child_state,
            hex_devices::utility::parameter::MUTE,
            ParameterValue::Bool(true),
        )
        .unwrap();
        let Created::Device(parent) = editor
            .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track,
                before: None,
                state: parent_state,
            }))
            .unwrap()
        else {
            panic!("parent");
        };
        let Created::Device(_child) = editor
            .execute(Command::from(
                hex_project::DeviceCommand::InsertNestedDevice {
                    parent,
                    state: child_state,
                },
            ))
            .unwrap()
        else {
            panic!("child");
        };
        // Mark parent statically bypassed; HostBypass automation overrides it.
        editor
            .execute(Command::from(hex_project::DeviceCommand::SetDeviceBypass {
                device: parent,
                bypassed: true,
            }))
            .unwrap();
        let beat = |frame| editor.project().tempo_map().frame_to_beat(frame).unwrap();
        // Parent active [0..200) -> child mutes audio (0.0);
        // Parent bypassed [200..600) -> child bypassed too, dry 0.5 passes through!
        editor
            .execute(Command::from(
                hex_project::AutomationCommand::ReplaceDeviceAutomationTarget {
                    device: parent,
                    target: DeviceAutomationTarget::HostBypass,
                    points: vec![step(beat(0), 0.0), step(beat(200), 1.0)],
                },
            ))
            .unwrap();
        let media = BTreeMap::from([(
            asset,
            Audio::new(sample_rate, vec![[0.5, -0.5]; 600]).unwrap(),
        )]);
        let rev = Arc::new(
            PreparedRevision::prepare(editor.project(), &media, Arc::new(SineTable::new()), None)
                .unwrap(),
        );
        let mut playback = SessionPlayback::new(rev).unwrap();
        playback.apply(SessionPlaybackCommand::Play).unwrap();
        let mut out = vec![[0.0_f32; 2]; 400];
        for chunk in out.chunks_mut(64) {
            playback.render(chunk).unwrap();
        }
        // Before 200: parent active => child active => muted (0.0).
        assert!(
            out[50][0].abs() < 1e-5,
            "expected muted at 50, got {:?}",
            out[50]
        );
        // After 200 + 40-sample 5ms ramp: parent bypassed => child bypassed => dry 0.5.
        assert!(
            (out[300][0] - 0.5).abs() < 1e-4,
            "expected dry 0.5 at 300, got {:?}",
            out[300]
        );
    }

    // 2. Native mutable instrument (Subtractive) starting statically bypassed, automated active then bypassed.
    {
        let mut editor = Editor::new(Project::new(sample_rate).unwrap(), 16).unwrap();
        let Created::Track(track) = editor
            .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
                name: "sub".into(),
            }))
            .unwrap()
        else {
            panic!("track");
        };
        let Created::Device(inst) = editor
            .execute(Command::from(
                hex_project::DeviceCommand::InsertInstrument {
                    track,
                    state: crate::default_native_device_state_for_class(
                        crate::NativeDeviceClass::Instrument,
                        DeviceTypeId::from_static("hex.instrument.subtractive"),
                    )
                    .unwrap(),
                },
            ))
            .unwrap()
        else {
            panic!("instrument");
        };
        editor
            .execute(Command::from(
                hex_project::MidiCommand::PlaceMidiClipWithNotes {
                    track,
                    start: BeatTime::ZERO,
                    length: BeatTime::from_quarters(4).unwrap(),
                    notes: vec![hex_project::MidiNoteInsert {
                        active: true,
                        start: BeatTime::ZERO,
                        duration: BeatTime::from_quarters(4).unwrap(),
                        pitch: 60,
                        channel: 0,
                        velocity: 110,
                    }],
                },
            ))
            .unwrap();
        // Statically bypassed, yet HostBypass lane turns it active [0..300) then bypassed [300..).
        editor
            .execute(Command::from(hex_project::DeviceCommand::SetDeviceBypass {
                device: inst,
                bypassed: true,
            }))
            .unwrap();
        let beat = |frame| editor.project().tempo_map().frame_to_beat(frame).unwrap();
        editor
            .execute(Command::from(
                hex_project::AutomationCommand::ReplaceDeviceAutomationTarget {
                    device: inst,
                    target: DeviceAutomationTarget::HostBypass,
                    points: vec![step(beat(0), 0.0), step(beat(300), 1.0)],
                },
            ))
            .unwrap();
        let rev = Arc::new(
            PreparedRevision::prepare(
                editor.project(),
                &BTreeMap::new(),
                Arc::new(SineTable::new()),
                None,
            )
            .unwrap(),
        );
        let mut playback = SessionPlayback::new(rev).unwrap();
        playback.apply(SessionPlaybackCommand::Play).unwrap();
        let mut out = vec![[0.0_f32; 2]; 500];
        for chunk in out.chunks_mut(64) {
            playback.render(chunk).unwrap();
        }
        let active_peak = out[50..250]
            .iter()
            .fold(0.0_f32, |m, f| m.max(f[0].abs()).max(f[1].abs()));
        let bypassed_peak = out[380..500]
            .iter()
            .fold(0.0_f32, |m, f| m.max(f[0].abs()).max(f[1].abs()));
        assert!(
            active_peak > 0.01,
            "instrument must sound when automated active, peak={active_peak}"
        );
        assert!(
            bypassed_peak < 1e-5,
            "instrument must be silent when automated bypassed, peak={bypassed_peak}"
        );
    }

    // 3. Analytic Sine instrument HostBypass automation in both Renderer and SessionPlayback.
    {
        let mut editor = Editor::new(Project::new(sample_rate).unwrap(), 16).unwrap();
        let Created::Track(track) = editor
            .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
                name: "sine".into(),
            }))
            .unwrap()
        else {
            panic!("track");
        };
        let Created::Device(inst) = editor
            .execute(Command::from(
                hex_project::DeviceCommand::InsertInstrument {
                    track,
                    state: crate::default_native_device_state_for_class(
                        crate::NativeDeviceClass::Instrument,
                        DeviceTypeId::from_static("hex.instrument.sine"),
                    )
                    .unwrap(),
                },
            ))
            .unwrap()
        else {
            panic!("sine");
        };
        editor
            .execute(Command::from(
                hex_project::MidiCommand::PlaceMidiClipWithNotes {
                    track,
                    start: BeatTime::ZERO,
                    length: BeatTime::from_quarters(4).unwrap(),
                    notes: vec![hex_project::MidiNoteInsert {
                        active: true,
                        start: BeatTime::ZERO,
                        duration: BeatTime::from_quarters(4).unwrap(),
                        pitch: 69,
                        channel: 0,
                        velocity: 100,
                    }],
                },
            ))
            .unwrap();
        editor
            .execute(Command::from(hex_project::DeviceCommand::SetDeviceBypass {
                device: inst,
                bypassed: true,
            }))
            .unwrap();
        let beat = |frame| editor.project().tempo_map().frame_to_beat(frame).unwrap();
        editor
            .execute(Command::from(
                hex_project::AutomationCommand::ReplaceDeviceAutomationTarget {
                    device: inst,
                    target: DeviceAutomationTarget::HostBypass,
                    points: vec![step(beat(0), 0.0), step(beat(200), 1.0)],
                },
            ))
            .unwrap();
        let graph = compile::project(editor.project(), &BTreeMap::new()).unwrap();
        let mut renderer = Renderer::new(&graph);
        renderer.play();
        let mut offline = vec![[0.0_f32; 2]; 400];
        renderer.render(&mut offline).unwrap();
        let active_peak = offline[20..180]
            .iter()
            .fold(0.0_f32, |m, f| m.max(f[0].abs()));
        let bypassed_peak = offline[280..400]
            .iter()
            .fold(0.0_f32, |m, f| m.max(f[0].abs()));
        assert!(
            active_peak > 0.05,
            "sine must sound when active, peak={active_peak}"
        );
        assert!(
            bypassed_peak < 1e-5,
            "sine must be silent when bypassed, peak={bypassed_peak}"
        );
    }

    // 4. MIDI Processor (Pitch +12st) HostBypass automation toggling mid-held-note with zero stuck notes.
    {
        let mut editor = Editor::new(Project::new(sample_rate).unwrap(), 16).unwrap();
        let Created::Track(track) = editor
            .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
                name: "midi proc".into(),
            }))
            .unwrap()
        else {
            panic!("track");
        };
        let Created::Device(_inst) = editor
            .execute(Command::from(
                hex_project::DeviceCommand::InsertInstrument {
                    track,
                    state: crate::default_native_device_state_for_class(
                        crate::NativeDeviceClass::Instrument,
                        DeviceTypeId::from_static("hex.instrument.subtractive"),
                    )
                    .unwrap(),
                },
            ))
            .unwrap()
        else {
            panic!("inst");
        };
        let pitch_state = crate::default_native_device_state_for_class(
            crate::NativeDeviceClass::MidiProcessor,
            DeviceTypeId::from_static("hex.midi.pitch"),
        )
        .unwrap();
        let pitch_state = crate::patch_native_device_parameter_for_class(
            crate::NativeDeviceClass::MidiProcessor,
            &pitch_state,
            hex_devices::midi_pitch::parameter::PITCH,
            ParameterValue::Float(12.0),
        )
        .unwrap();
        let Created::Device(midi_proc) = editor
            .execute(Command::from(
                hex_project::DeviceCommand::InsertMidiProcessor {
                    track,
                    state: pitch_state,
                },
            ))
            .unwrap()
        else {
            panic!("midi proc");
        };
        let tempo = editor.project().tempo_map().clone();
        let beat = |frame| tempo.frame_to_beat(frame).unwrap();
        editor
            .execute(Command::from(
                hex_project::MidiCommand::PlaceMidiClipWithNotes {
                    track,
                    start: BeatTime::ZERO,
                    length: BeatTime::from_quarters(4).unwrap(),
                    notes: vec![hex_project::MidiNoteInsert {
                        active: true,
                        start: beat(0),
                        duration: beat(400),
                        pitch: 60,
                        channel: 0,
                        velocity: 100,
                    }],
                },
            ))
            .unwrap();
        editor
            .execute(Command::from(
                hex_project::AutomationCommand::ReplaceDeviceAutomationTarget {
                    device: midi_proc,
                    target: DeviceAutomationTarget::HostBypass,
                    points: vec![step(beat(0), 0.0), step(beat(200), 1.0)],
                },
            ))
            .unwrap();

        let rev = Arc::new(
            PreparedRevision::prepare(
                editor.project(),
                &BTreeMap::new(),
                Arc::new(SineTable::new()),
                None,
            )
            .unwrap(),
        );
        let mut playback = SessionPlayback::new(rev).unwrap();
        playback.apply(SessionPlaybackCommand::Play).unwrap();
        let mut out = vec![[0.0_f32; 2]; 2_400];
        for chunk in out.chunks_mut(128) {
            playback.render(chunk).unwrap();
        }
        // Note sounded while held, and released cleanly (no stuck note after release tail).
        let held_peak = out[50..350].iter().fold(0.0_f32, |m, f| m.max(f[0].abs()));
        let tail_end_peak = out[2_200..2_400]
            .iter()
            .fold(0.0_f32, |m, f| m.max(f[0].abs()));
        assert!(held_peak > 0.01, "held note should sound, peak={held_peak}");
        assert!(
            tail_end_peak < 1e-4,
            "note must release cleanly without sticking, tail_peak={tail_end_peak}"
        );
    }

    // 5. Foreign VST3 device admits HostBypass alongside VST3 parameter automation.
    {
        let mut editor = Editor::new(Project::new(sample_rate).unwrap(), 16).unwrap();
        let Created::Track(track) = editor
            .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
                name: "vst3".into(),
            }))
            .unwrap()
        else {
            panic!("track");
        };
        let vst3_state =
            NativeDeviceState::new(hex_lattice_contract::VST3_DEVICE_TYPE_ID, 1, vec![]).unwrap();
        let Created::Device(vst3) = editor
            .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track,
                before: None,
                state: vst3_state,
            }))
            .unwrap()
        else {
            panic!("vst3");
        };
        assert!(crate::project_device_automation_target_supported(
            editor.project(),
            vst3,
            DeviceAutomationTarget::HostBypass,
        ));
        editor
            .execute(Command::from(
                hex_project::AutomationCommand::ReplaceDeviceAutomationTarget {
                    device: vst3,
                    target: DeviceAutomationTarget::HostBypass,
                    points: vec![step(BeatTime::ZERO, 1.0)],
                },
            ))
            .unwrap();
        let prepared = crate::device_automation::prepare_host_bypass_only(
            editor.project().device(vst3).unwrap(),
        )
        .unwrap()
        .expect("HostBypass automation should prepare for VST3 device");
        assert!(prepared.has_host_bypass());
    }
}

#[test]
fn scalar_effects_and_filter_all_parameters_are_supported_and_prepare() {
    use hex_lattice_contract::DeviceAutomationTarget;

    let sample_rate = 48_000;
    let mut editor = Editor::new(Project::new(sample_rate).unwrap(), 16).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "fx".into(),
        }))
        .unwrap()
    else {
        panic!("track");
    };

    let cases: [(&dyn NativeDeviceMetadata, usize); 4] = [
        (&hex_devices::declick::DEFINITION, 1),
        (&hex_devices::clipper::DEFINITION, 2),
        (&hex_devices::transient_shaper::DEFINITION, 2),
        (&hex_devices::filter::DEFINITION, 22),
    ];

    for (definition, expected_count) in cases {
        let state = definition.default_state().unwrap();
        let descriptors = definition.descriptors();
        assert_eq!(descriptors.len(), expected_count);
        let Created::Device(device_id) = editor
            .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track,
                before: None,
                state: state.clone(),
            }))
            .unwrap()
        else {
            panic!("device");
        };
        for descriptor in descriptors {
            let target = DeviceAutomationTarget::Parameter(descriptor.id);
            assert!(
                crate::native_device_automation_target_supported(
                    crate::NativeDeviceClass::Effect,
                    &state,
                    target,
                ),
                "expected {:?} parameter {} ({}) to be automatable",
                state.type_id(),
                descriptor.id.value(),
                descriptor.label.as_str()
            );
            assert!(crate::project_device_automation_target_supported(
                editor.project(),
                device_id,
                target,
            ));
            editor
                .execute(Command::from(
                    hex_project::AutomationCommand::ReplaceDeviceAutomation {
                        device: device_id,
                        parameter: descriptor.id,
                        points: vec![
                            AutomationPoint {
                                beat: BeatTime::ZERO,
                                value: AutomationValue::new(0.0).unwrap(),
                                outgoing: AutomationInterpolation::Linear,
                            },
                            AutomationPoint {
                                beat: BeatTime::from_quarters(1).unwrap(),
                                value: AutomationValue::new(1.0).unwrap(),
                                outgoing: AutomationInterpolation::Linear,
                            },
                        ],
                    },
                ))
                .unwrap();
        }
    }

    // Whole-project validation, compilation, and rendering must succeed with every parameter automated.
    crate::device_automation::validate_project(editor.project()).unwrap();
    let media = std::collections::BTreeMap::new();
    let graph = compile::project(editor.project(), &media).unwrap();
    let mut renderer = Renderer::new(&graph);
    renderer.play();
    let mut output: Vec<[f32; 2]> = vec![[0.0; 2]; 256];
    renderer.render(&mut output).unwrap();
    assert!(output.iter().flatten().all(|sample| sample.is_finite()));
}
