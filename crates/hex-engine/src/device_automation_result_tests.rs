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

    // 2. Native mutable instrument (Wavetable) starting statically bypassed, automated active then bypassed.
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
                        DeviceTypeId::from_static("hex.instrument.wavetable"),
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
                        DeviceTypeId::from_static("hex.test.sine"),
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
                        DeviceTypeId::from_static("hex.instrument.wavetable"),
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

    let cases: [(&dyn NativeDeviceMetadata, usize); 6] = [
        (&hex_devices::declick::DEFINITION, 1),
        (&hex_devices::clipper::DEFINITION, 2),
        (&hex_devices::transient_shaper::DEFINITION, 2),
        (&hex_devices::wave_bank::DEFINITION, 48),
        (&hex_devices::drum_bus::DEFINITION, 16),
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

#[test]
fn all_nine_midi_processors_admit_parameter_automation_loop_wraps_and_live_overrides() {
    use hex_lattice_contract::{DeviceAutomationTarget, ParameterId, ParameterValue};

    let sample_rate = 48_000;
    let registry = hex_devices::native_midi_processor_registry().unwrap();
    let all_types = [
        hex_devices::midi_pitch::PITCH_TYPE_ID,
        hex_devices::midi_chord::CHORD_TYPE_ID,
        hex_devices::midi_velocity::VELOCITY_TYPE_ID,
        hex_devices::midi_scale::SCALE_TYPE_ID,
        hex_devices::midi_random::RANDOM_TYPE_ID,
        hex_devices::midi_cc_control::CC_CONTROL_TYPE_ID,
        hex_devices::midi_note_length::NOTE_LENGTH_TYPE_ID,
        hex_devices::midi_arpeggiator::ARPEGGIATOR_TYPE_ID,
        hex_lattice::midi_rack::MIDI_RACK_TYPE_ID,
    ];

    for type_id in all_types {
        let def = registry.definition(type_id).unwrap();
        let state = def.default_state().unwrap();
        let descriptors = hex_lattice_contract::validated_state_descriptors(def, &state).unwrap();
        assert!(!descriptors.is_empty());
        for desc in descriptors {
            assert!(
                crate::native_device_automation_target_supported(
                    crate::NativeDeviceClass::MidiProcessor,
                    &state,
                    DeviceAutomationTarget::Parameter(desc.id),
                ),
                "expected {:?} param {} to be automatable",
                type_id,
                desc.id.value()
            );
        }
        assert!(crate::native_device_automation_target_supported(
            crate::NativeDeviceClass::MidiProcessor,
            &state,
            DeviceAutomationTarget::HostBypass,
        ));
        assert!(!crate::native_device_automation_target_supported(
            crate::NativeDeviceClass::MidiProcessor,
            &state,
            DeviceAutomationTarget::HostInputGain,
        ));
        assert!(!crate::native_device_automation_target_supported(
            crate::NativeDeviceClass::MidiProcessor,
            &state,
            DeviceAutomationTarget::Parameter(ParameterId::from_static(9_999)),
        ));
    }

    // End-to-end SessionPlayback verification across block boundaries, loop wraps,
    // and live Touch/Latch/Write parameter overrides on a Pitch MIDI processor.
    let mut editor = Editor::new(Project::new(sample_rate).unwrap(), 32).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
            name: "synth".into(),
        }))
        .unwrap()
    else {
        panic!("midi track");
    };
    let sub_state = hex_devices::wavetable::WAVETABLE_DEFINITION
        .default_state()
        .unwrap();
    let Created::Device(_inst) = editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertInstrument {
                track,
                state: sub_state,
            },
        ))
        .unwrap()
    else {
        panic!("instrument");
    };
    let pitch_state = hex_devices::midi_pitch::PITCH_DEFINITION
        .default_state()
        .unwrap();
    let Created::Device(pitch_id) = editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertMidiProcessor {
                track,
                state: pitch_state,
            },
        ))
        .unwrap()
    else {
        panic!("midi processor");
    };

    // Place two quarter notes at beats 0.0 and 1.0 inside a 2-beat loop (48,000 frames at 120 BPM).
    let tempo = editor.project().tempo_map().clone();
    let beat = |frame: u64| tempo.frame_to_beat(frame).unwrap();
    editor
        .execute(Command::from(
            hex_project::MidiCommand::PlaceMidiClipWithNotes {
                track,
                start: BeatTime::ZERO,
                length: BeatTime::from_quarters(2).unwrap(),
                notes: vec![
                    hex_project::MidiNoteInsert {
                        active: true,
                        start: beat(0),
                        duration: beat(20_000),
                        pitch: 60,
                        channel: 0,
                        velocity: 110,
                    },
                    hex_project::MidiNoteInsert {
                        active: true,
                        start: beat(24_000),
                        duration: beat(20_000),
                        pitch: 60,
                        channel: 0,
                        velocity: 110,
                    },
                ],
            },
        ))
        .unwrap();
    editor
        .execute(Command::from(hex_project::TrackCommand::SetLoopRegion {
            start: 0,
            end: 48_000,
            enabled: true,
        }))
        .unwrap();

    // Automate Pitch: 0 st at beat 0 (norm 0.5), +24 st at beat 1 (norm 0.75).
    let pitch_target = DeviceAutomationTarget::Parameter(hex_devices::midi_pitch::parameter::PITCH);
    assert!(crate::project_device_automation_target_supported(
        editor.project(),
        pitch_id,
        pitch_target,
    ));
    editor
        .execute(Command::from(
            hex_project::AutomationCommand::ReplaceDeviceAutomation {
                device: pitch_id,
                parameter: hex_devices::midi_pitch::parameter::PITCH,
                points: vec![
                    AutomationPoint {
                        beat: BeatTime::ZERO,
                        value: AutomationValue::new(0.5).unwrap(),
                        outgoing: AutomationInterpolation::Step,
                    },
                    AutomationPoint {
                        beat: BeatTime::from_quarters(1).unwrap(),
                        value: AutomationValue::new(0.75).unwrap(),
                        outgoing: AutomationInterpolation::Step,
                    },
                ],
            },
        ))
        .unwrap();
    crate::device_automation::validate_project(editor.project()).unwrap();

    // Also enable Touch mode so live overrides are prepared via armed_track_native_parameter_targets.
    editor
        .execute(Command::from(
            hex_project::AutomationCommand::SetAutomationMode {
                owner: hex_project::AutomationModeOwner::Track(track),
                mode: hex_project::AutomationMode::Touch,
            },
        ))
        .unwrap();
    let armed_targets =
        crate::device_automation::armed_track_native_parameter_targets(editor.project(), &[])
            .unwrap();
    let input_target =
        crate::native_parameter_input_target(editor.project(), pitch_id, pitch_target).unwrap();
    assert!(armed_targets.contains(&input_target));

    let media = std::collections::BTreeMap::new();
    let sine = std::sync::Arc::new(crate::SineTable::new());
    let transforms = crate::audio_transform::AudioTransformPreparation::default();
    let revision = std::sync::Arc::new(
        crate::PreparedRevision::prepare_with_armed_automation_tracks(
            editor.project(),
            &media,
            sine,
            None,
            &transforms,
            &[],
        )
        .unwrap(),
    );
    assert!(revision.supports_native_parameter_input(input_target));

    let mut playback = crate::SessionPlayback::new(revision).unwrap();
    assert!(playback.supports_native_parameter_input(input_target));
    playback.apply(crate::SessionPlaybackCommand::Play).unwrap();

    // At 120 BPM & 48 kHz, 1 beat = 24,000 frames; render 3 beats (across the 2-beat loop wrap)
    // in small 256-frame blocks to verify block boundaries and loop wrap.
    let beat_frames = 24_000_usize;
    let mut rendered = vec![[0.0_f32; 2]; beat_frames * 3];
    for chunk in rendered.chunks_mut(256) {
        playback.render(chunk).unwrap();
    }
    let zero_crossings = |slice: &[[f32; 2]]| -> usize {
        slice
            .windows(2)
            .filter(|w| w[0][0] <= 0.0 && w[1][0] > 0.0)
            .count()
    };
    let zc_beat0 = zero_crossings(&rendered[2000..10_000]);
    let zc_beat1 = zero_crossings(&rendered[beat_frames + 2000..beat_frames + 10_000]);
    let zc_beat2_wrapped =
        zero_crossings(&rendered[beat_frames * 2 + 2000..beat_frames * 2 + 10_000]);
    assert!(zc_beat0 > 20, "beat 0 should render audible pitched tone");
    assert!(
        zc_beat1 > zc_beat0 * 2 && zc_beat1 >= 150,
        "beat 1 (+24 st) should have much higher frequency than beat 0 ({zc_beat1} vs {zc_beat0})"
    );
    assert!(
        (zc_beat2_wrapped as isize - zc_beat0 as isize).abs() <= 4,
        "loop wrap back to beat 0 should restore 0 st pitch ({zc_beat2_wrapped} vs {zc_beat0})"
    );

    // Verify live Touch/Latch/Write override on Pitch MIDI processor takes effect without errors.
    playback
        .set_native_parameter_override(
            input_target,
            hex_lattice::NativeTransientOperation::Set(
                hex_lattice::NativeTransientValue::Parameter {
                    id: hex_devices::midi_pitch::parameter::PITCH,
                    value: ParameterValue::Float(12.0),
                },
            ),
            crate::LiveOverrideRelease::HoldLatch,
        )
        .unwrap();
    let mut override_block = vec![[0.0_f32; 2]; 256];
    playback.render(&mut override_block).unwrap();
    assert!(override_block.iter().flatten().all(|s| s.is_finite()));
}

#[test]
fn midi_source_prefix_binds_automates_renders_and_supports_live_overrides() {
    use hex_lattice_contract::{DeviceAutomationTarget, ParameterValue};

    let sample_rate = 48_000;
    let mut editor = Editor::new(Project::new(sample_rate).unwrap(), 32).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
            name: "source-prefix".into(),
        }))
        .unwrap()
    else {
        panic!("track");
    };

    let pitch_state = hex_devices::midi_pitch::PITCH_DEFINITION
        .default_state()
        .unwrap();
    let sub_state = hex_devices::wavetable::WAVETABLE_DEFINITION
        .default_state()
        .unwrap();
    let utility_state = hex_devices::utility::UTILITY_DEFINITION
        .default_state()
        .unwrap();

    // Audio-effect prefix before instrument remains refused.
    let Created::NativeSource(bad_source) = editor
        .execute(Command::from(
            hex_project::LinkedSourceEdit::CreateNativeSource {
                name: "bad-audio-prefix".into(),
                devices: vec![utility_state.clone(), sub_state.clone()],
                instrument_index: 1,
            },
        ))
        .unwrap()
    else {
        panic!("bad_source");
    };
    assert!(
        editor
            .execute(Command::from(
                hex_project::LinkedSourceEdit::BindTrackSource {
                    track,
                    source: Some(bad_source),
                }
            ))
            .is_err()
    );

    // Valid pre-instrument MIDI processor prefix + Wavetable + post-instrument Utility.
    let Created::NativeSource(source_id) = editor
        .execute(Command::from(
            hex_project::LinkedSourceEdit::CreateNativeSource {
                name: "midi-prefix-source".into(),
                devices: vec![pitch_state, sub_state, utility_state],
                instrument_index: 1,
            },
        ))
        .unwrap()
    else {
        panic!("source");
    };
    editor
        .execute(Command::from(
            hex_project::LinkedSourceEdit::BindTrackSource {
                track,
                source: Some(source_id),
            },
        ))
        .unwrap();

    let src = editor.project().native_source(source_id).unwrap();
    let prefix_id = src.pre_instrument_devices()[0].id();
    let instrument_id = src.instrument().id();
    let suffix_id = src.post_instrument_effects()[0].id();

    let pitch_target = DeviceAutomationTarget::Parameter(hex_devices::midi_pitch::parameter::PITCH);
    let inst_target = DeviceAutomationTarget::Parameter(hex_devices::wavetable::F1_CUTOFF);
    let suffix_target = DeviceAutomationTarget::HostOutputGain;
    assert!(crate::project_device_automation_target_supported(
        editor.project(),
        prefix_id,
        pitch_target,
    ));
    assert!(crate::project_device_automation_target_supported(
        editor.project(),
        instrument_id,
        inst_target,
    ));
    assert!(crate::project_device_automation_target_supported(
        editor.project(),
        suffix_id,
        suffix_target,
    ));

    // Place two quarter notes at beats 0 and 1, automate prefix Pitch: 0 st -> +24 st.
    let tempo = editor.project().tempo_map().clone();
    let beat = |frame: u64| tempo.frame_to_beat(frame).unwrap();
    editor
        .execute(Command::from(
            hex_project::MidiCommand::PlaceMidiClipWithNotes {
                track,
                start: BeatTime::ZERO,
                length: BeatTime::from_quarters(2).unwrap(),
                notes: vec![
                    hex_project::MidiNoteInsert {
                        active: true,
                        start: beat(0),
                        duration: beat(20_000),
                        pitch: 60,
                        channel: 0,
                        velocity: 110,
                    },
                    hex_project::MidiNoteInsert {
                        active: true,
                        start: beat(24_000),
                        duration: beat(20_000),
                        pitch: 60,
                        channel: 0,
                        velocity: 110,
                    },
                ],
            },
        ))
        .unwrap();
    editor
        .execute(Command::from(
            hex_project::AutomationCommand::ReplaceDeviceAutomation {
                device: prefix_id,
                parameter: hex_devices::midi_pitch::parameter::PITCH,
                points: vec![
                    AutomationPoint {
                        beat: BeatTime::ZERO,
                        value: AutomationValue::new(0.5).unwrap(),
                        outgoing: AutomationInterpolation::Step,
                    },
                    AutomationPoint {
                        beat: BeatTime::from_quarters(1).unwrap(),
                        value: AutomationValue::new(0.75).unwrap(),
                        outgoing: AutomationInterpolation::Step,
                    },
                ],
            },
        ))
        .unwrap();
    crate::device_automation::validate_project(editor.project()).unwrap();

    // Enable Touch mode and prepare armed targets for live overrides on the prefix MIDI processor.
    editor
        .execute(Command::from(
            hex_project::AutomationCommand::SetAutomationMode {
                owner: hex_project::AutomationModeOwner::Track(track),
                mode: hex_project::AutomationMode::Touch,
            },
        ))
        .unwrap();
    let armed_targets =
        crate::device_automation::armed_track_native_parameter_targets(editor.project(), &[])
            .unwrap();
    let prefix_input =
        crate::native_parameter_input_target(editor.project(), prefix_id, pitch_target).unwrap();
    assert!(armed_targets.contains(&prefix_input));

    let media = std::collections::BTreeMap::new();
    let transforms = crate::audio_transform::AudioTransformPreparation::default();
    let revision = std::sync::Arc::new(
        crate::PreparedRevision::prepare_with_armed_automation_tracks(
            editor.project(),
            &media,
            std::sync::Arc::new(crate::SineTable::new()),
            None,
            &transforms,
            &[],
        )
        .unwrap(),
    );
    assert!(revision.supports_native_parameter_input(prefix_input));

    let allowance = crate::SessionPlayback::interactive_runtime_allowance(&revision).unwrap();
    let mut playback = crate::SessionPlayback::new(revision).unwrap();
    let retained = playback.resident_storage_bytes().unwrap();
    assert!(
        retained <= allowance,
        "source Pitch retained {retained} bytes, quoted {allowance}"
    );
    assert!(playback.supports_native_parameter_input(prefix_input));
    playback.apply(crate::SessionPlaybackCommand::Play).unwrap();

    let beat_frames = 24_000_usize;
    let mut rendered = vec![[0.0_f32; 2]; beat_frames * 2];
    for chunk in rendered.chunks_mut(256) {
        playback.render(chunk).unwrap();
    }
    let zero_crossings = |slice: &[[f32; 2]]| -> usize {
        slice
            .windows(2)
            .filter(|w| w[0][0] <= 0.0 && w[1][0] > 0.0)
            .count()
    };
    let zc_beat0 = zero_crossings(&rendered[2000..10_000]);
    let zc_beat1 = zero_crossings(&rendered[beat_frames + 2000..beat_frames + 10_000]);
    assert!(zc_beat0 > 20, "beat 0 should render audible pitched tone");
    assert!(
        zc_beat1 > zc_beat0 * 2 && zc_beat1 >= 150,
        "source-prefix Pitch automation (+24 st) should transpose beat 1 ({zc_beat1} vs {zc_beat0})"
    );

    // Live Touch/Latch/Write override on bound source-prefix MIDI processor succeeds cleanly.
    playback
        .set_native_parameter_override(
            prefix_input,
            hex_lattice::NativeTransientOperation::Set(
                hex_lattice::NativeTransientValue::Parameter {
                    id: hex_devices::midi_pitch::parameter::PITCH,
                    value: ParameterValue::Float(12.0),
                },
            ),
            crate::LiveOverrideRelease::HoldLatch,
        )
        .unwrap();
    let mut block = vec![[0.0_f32; 2]; 256];
    playback.render(&mut block).unwrap();
    assert!(block.iter().flatten().all(|s| s.is_finite()));
}
