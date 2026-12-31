//! Control-side preparation of an Arrangement VST3 instrument source.
use super::*;
use crate::Invalid;
use hex_lattice::foreign::ForeignNoteKind::{Off, On, PolyPressure};
use hex_project::{BeatTime, Editor, Project};
mod drum_pads;
mod held_move_clock;
mod overdub;

const VST3: DeviceTypeId = DeviceTypeId::from_static("hex.vst3");

struct InstrumentDefinition {
    identity: ProcessorInstanceIdentity,
    second: Option<ProcessorInstanceIdentity>,
    paired_move_timing: bool,
    instrument_profile: bool,
    epoch: u64,
}

pub(super) fn paired_effect(
    identity: ProcessorInstanceIdentity,
    epoch: u64,
) -> impl NativeDeviceDefinition {
    InstrumentDefinition {
        identity,
        second: None,
        paired_move_timing: true,
        instrument_profile: false,
        epoch,
    }
}

impl NativeDeviceMetadata for InstrumentDefinition {
    fn type_id(&self) -> DeviceTypeId {
        VST3
    }

    fn state_version(&self) -> u32 {
        1
    }

    fn descriptors(&self) -> &'static [ParameterDescriptor] {
        &[]
    }

    fn default_state(&self) -> Result<NativeDeviceState, DeviceContractError> {
        NativeDeviceState::new(VST3, 1, vec![19])
    }

    fn migrate_state(
        &self,
        state: &NativeDeviceState,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        if state != &self.default_state()? {
            return Err(DeviceContractError::MalformedState);
        }
        Ok(state.clone())
    }

    fn read_parameter(
        &self,
        _: &NativeDeviceState,
        _: ParameterId,
    ) -> Result<ParameterValue, DeviceContractError> {
        Err(DeviceContractError::UnknownParameter)
    }

    fn patch_parameter(
        &self,
        _: &NativeDeviceState,
        _: ParameterId,
        _: ParameterValue,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        Err(DeviceContractError::UnknownParameter)
    }
}

impl NativeDeviceDefinition for InstrumentDefinition {
    fn prepare_matrix(
        &self,
        state: &NativeDeviceState,
    ) -> Result<StereoMatrix, DeviceContractError> {
        self.migrate_state(state)?;
        Ok(StereoMatrix::identity())
    }

    fn prepare_instance_runtime_factory(
        &self,
        identity: ProcessorInstanceIdentity,
        state: &NativeDeviceState,
        context: &DevicePreparationContext<'_>,
    ) -> Result<Option<PreparedProcessorFactory>, DeviceContractError> {
        self.migrate_state(state)?;
        if (identity != self.identity && Some(identity) != self.second)
            || !matches!(context.sample_rate, 44_100 | 48_000)
        {
            return Err(DeviceContractError::InvalidId);
        }
        let (quantum, latency, bridge) = if self.paired_move_timing {
            (256, 0, 512)
        } else {
            (8, 3, 16)
        };
        let facts = PreparedForeignProcessor::new(quantum, latency, bridge)?.with_binding(
            hex_lattice_contract::ForeignProcessorBinding {
                root: 1,
                instance: identity.device_id(),
                graph: 1,
                epoch: self.epoch,
            },
        )?;
        let facts = if self.instrument_profile {
            facts.with_instrument_profile()
        } else {
            facts
        };
        Ok(Some(PreparedProcessorFactory::Foreign(facts)))
    }
}

fn fixture() -> (Editor, ProcessorInstanceIdentity) {
    fixture_with_duration(BeatTime::from_ratio(1, 1).unwrap())
}

fn fixture_with_duration(duration: BeatTime) -> (Editor, ProcessorInstanceIdentity) {
    fixture_at_rate(48_000, duration)
}

fn fixture_at_rate(rate: u32, duration: BeatTime) -> (Editor, ProcessorInstanceIdentity) {
    let mut editor = Editor::new(Project::new(rate).unwrap(), 16).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
            name: "synth".into(),
        }))
        .unwrap()
    else {
        panic!("track");
    };
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertInstrument {
                track,
                state: NativeDeviceState::new(VST3, 1, vec![19]).unwrap(),
            },
        ))
        .unwrap();
    let device = editor.project().track(track).unwrap().instrument().unwrap();
    let owner = ProcessorChainOwner::Track(track.value());
    let identity = ProcessorInstanceIdentity::new(owner, device.id().value()).unwrap();
    let beat = BeatTime::from_ratio(1, 1).unwrap();
    let Created::Clip(clip) = editor
        .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
            track,
            start: BeatTime::ZERO,
            length: beat,
        }))
        .unwrap()
    else {
        panic!("clip");
    };
    editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
            clip,
            start: BeatTime::ZERO,
            duration,
            pitch: 60,
            channel: 2,
            velocity: 101,
        }))
        .unwrap();
    (editor, identity)
}

fn prepare(
    editor: &Editor,
    identity: ProcessorInstanceIdentity,
    instrument_profile: bool,
) -> Result<Arc<PreparedRevision>, Invalid> {
    prepare_epoch(editor, identity, instrument_profile, 1)
}

fn prepare_epoch(
    editor: &Editor,
    identity: ProcessorInstanceIdentity,
    instrument_profile: bool,
    epoch: u64,
) -> Result<Arc<PreparedRevision>, Invalid> {
    prepare_instruments(editor, identity, None, instrument_profile, epoch)
}

fn prepare_instruments(
    editor: &Editor,
    identity: ProcessorInstanceIdentity,
    second: Option<ProcessorInstanceIdentity>,
    instrument_profile: bool,
    epoch: u64,
) -> Result<Arc<PreparedRevision>, Invalid> {
    prepare_instruments_with_media(
        editor,
        identity,
        second,
        instrument_profile,
        epoch,
        &std::collections::BTreeMap::new(),
    )
}

fn prepare_instruments_with_media(
    editor: &Editor,
    identity: ProcessorInstanceIdentity,
    second: Option<ProcessorInstanceIdentity>,
    instrument_profile: bool,
    epoch: u64,
    media: &std::collections::BTreeMap<hex_project::AssetId, crate::Audio>,
) -> Result<Arc<PreparedRevision>, Invalid> {
    let definition = InstrumentDefinition {
        identity,
        second,
        paired_move_timing: false,
        instrument_profile,
        epoch,
    };
    let definitions: [&dyn NativeDeviceDefinition; 5] = [
        &definition,
        &hex_devices::utility::UTILITY_DEFINITION,
        &hex_devices::compressor::COMPRESSOR_DEFINITION,
        &hex_devices::delay::DelayDefinition,
        &hex_devices::limiter::LimiterDefinition,
    ];
    let registry = NativeDeviceRegistry::new(&definitions).unwrap();
    PreparedRevision::prepare_with_effect_registry(
        editor.project(),
        media,
        Arc::new(SineTable::new()),
        None,
        &registry,
    )
    .map(Arc::new)
}

fn native_to_hosted_replacement(
    shared_predecessor: bool,
) -> (Arc<PreparedRevision>, Arc<PreparedRevision>) {
    let (mut editor, initial) = fixture();
    let track = editor.project().tracks()[0].id();
    let original = editor
        .project()
        .track(track)
        .unwrap()
        .instrument()
        .unwrap()
        .id();
    let sine = crate::default_native_device_state_for_class(
        crate::NativeDeviceClass::Instrument,
        hex_project::TEST_INSTRUMENT_TYPE_ID,
    )
    .unwrap();
    let Created::Device(native) = editor
        .execute(Command::from(
            hex_project::DeviceCommand::ReplaceTrackInstrument {
                track,
                replacing: original,
                state: sine,
            },
        ))
        .unwrap()
    else {
        panic!("native instrument");
    };
    let contributor = if shared_predecessor {
        let source = editor.project().track(track).unwrap().source_id().unwrap();
        let Created::Track(contributor) = editor
            .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
                name: "contributor".into(),
            }))
            .unwrap()
        else {
            panic!("contributor");
        };
        editor
            .execute(Command::from(
                hex_project::LinkedSourceEdit::BindTrackSource {
                    track: contributor,
                    source: Some(source),
                },
            ))
            .unwrap();
        Some(contributor)
    } else {
        None
    };
    let previous = prepare(&editor, initial, true).unwrap();
    if let Some(contributor) = contributor {
        editor
            .execute(Command::from(hex_project::TrackCommand::RemoveTrack(
                contributor,
            )))
            .unwrap();
    }
    let Created::Device(foreign) = editor
        .execute(Command::from(
            hex_project::DeviceCommand::ReplaceTrackInstrument {
                track,
                replacing: native,
                state: NativeDeviceState::new(VST3, 1, vec![19]).unwrap(),
            },
        ))
        .unwrap()
    else {
        panic!("foreign instrument");
    };
    let identity =
        ProcessorInstanceIdentity::new(ProcessorChainOwner::Track(track.value()), foreign.value())
            .unwrap();
    (previous, prepare(&editor, identity, true).unwrap())
}

#[test]
fn staged_native_to_hosted_replacement_requests_a_cut_without_touching_the_sine() {
    let (previous, prepared) = native_to_hosted_replacement(false);
    let mut playing = SessionPlayback::new(Arc::clone(&previous)).unwrap();
    let mut reference = SessionPlayback::new(previous).unwrap();
    let mut actual = [[0.0; 2]; 64];
    let mut expected = actual;
    for playback in [&mut playing, &mut reference] {
        playback.apply(SessionPlaybackCommand::Play).unwrap();
        playback.render(&mut actual).unwrap();
    }
    assert!(actual.iter().any(|&sample| sample != [0.0; 2]));

    let mut ordinary = SessionPlayback::new(Arc::clone(&prepared)).unwrap();
    assert!(matches!(
        ordinary.try_inherit_state_live_from(&mut playing),
        Err(super::super::foreign_arrangement::INCOMPATIBLE_HANDOFF)
    ));
    let mut staged = SessionPlayback::new(prepared).unwrap();
    staged.handoff_policy.require_continuous_insert = true;
    assert!(matches!(
        staged.try_inherit_state_live_from(&mut playing),
        Err(SessionPlaybackError::DeviceInsertNeedsConfirmation)
    ));
    assert_eq!(playing.performance_frame(), 64);
    playing.render(&mut actual).unwrap();
    reference.render(&mut expected).unwrap();
    assert_eq!(actual, expected);
}

#[test]
fn staged_native_to_hosted_replacement_refuses_a_shared_predecessor() {
    use super::super::foreign_arrangement::{FrameContext, INCOMPATIBLE_HANDOFF};

    let (previous, prepared) = native_to_hosted_replacement(true);
    assert!(previous.source_routing().is_shared(0));
    assert!(!prepared.source_routing().is_shared(0));
    let before = SessionPlayback::new(previous).unwrap();
    let mut candidate = SessionPlayback::new(prepared).unwrap();
    assert!(matches!(
        candidate.foreign_arrangement.plan_handoff(
            &before.foreign_arrangement,
            [&candidate.revision, &before.revision],
            FrameContext {
                performance: 64,
                arrangement: 64,
                loop_pass: 0,
                playing: true,
                chase: false,
                interactive_onset_floor: None,
            },
            None,
            true,
            crate::session_playback::foreign_arrangement::HeldInstrumentCut::Unsupported,
            None,
            None,
            [None, None],
            None,
            None,
        ),
        Err(INCOMPATIBLE_HANDOFF)
    ));
}

#[test]
fn live_new_track_and_second_instrument_keep_the_first_gate_and_clock() {
    install_second_instrument(false);
}

#[test]
fn routed_instrument_insert_preserves_held_notes_and_refuses_pending_print_audio() {
    install_second_instrument(true);
}

fn install_second_instrument(with_print: bool) {
    use crate::signal_graph::FreshHistory;
    let (mut editor, first) = fixture();
    let mut playing = SessionPlayback::new(prepare(&editor, first, true).unwrap()).unwrap();
    let mut endpoint = NoteEndpoint::default();
    playing.apply(SessionPlaybackCommand::Play).unwrap();
    endpoint.render(&mut playing, &mut [[0.0; 2]; 32]).unwrap();
    let first_note = endpoint.notes[0].1;
    let Created::Track(track) = editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
            name: "second".into(),
        }))
        .unwrap()
    else {
        panic!("second track")
    };
    let mut empty = SessionPlayback::new(prepare(&editor, first, true).unwrap()).unwrap();
    empty
        .inherit_state(&mut playing)
        .expect("append independent empty track during play");
    assert_eq!(empty.performance_frame(), 32);
    endpoint.render(&mut empty, &mut [[0.0; 2]; 32]).unwrap();
    assert!(endpoint.notes.is_empty());
    let (fresh, probe_track) = if with_print {
        let Created::Track(destination) = editor
            .execute(Command::from(hex_project::TrackCommand::AddTrack {
                name: "print".into(),
            }))
            .unwrap()
        else {
            panic!("print track")
        };
        let mut added = SessionPlayback::new(prepare(&editor, first, true).unwrap()).unwrap();
        added.inherit_state(&mut empty).unwrap();
        editor
            .execute(Command::from(
                hex_project::RoutingCommand::AssignTrackAudioInput {
                    destination,
                    source: Some(hex_project::RoutingOwner::Track(track)),
                },
            ))
            .unwrap();
        empty = SessionPlayback::new(prepare(&editor, first, true).unwrap()).unwrap();
        empty.inherit_state(&mut added).unwrap();
        (
            FreshHistory::RoutedInstrument {
                source: track,
                destination,
            },
            destination,
        )
    } else {
        (FreshHistory::Track(track), track)
    };
    let Created::Clip(clip) = editor
        .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
            track,
            start: BeatTime::ZERO,
            length: BeatTime::from_quarters(1).unwrap(),
        }))
        .unwrap()
    else {
        panic!("clip")
    };
    editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
            clip,
            start: BeatTime::ZERO,
            duration: BeatTime::from_ratio(1, 128).unwrap(),
            pitch: 67,
            channel: 2,
            velocity: 100,
        }))
        .unwrap();
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertInstrument {
                track,
                state: NativeDeviceState::new(VST3, 1, vec![19]).unwrap(),
            },
        ))
        .unwrap();
    let device = editor.project().track(track).unwrap().instrument().unwrap();
    let second = ProcessorInstanceIdentity::new(
        ProcessorChainOwner::Track(track.value()),
        device.id().value(),
    )
    .unwrap();
    let mut candidate =
        SessionPlayback::new(prepare_instruments(&editor, first, Some(second), true, 1).unwrap())
            .unwrap();
    {
        let target = candidate.compensation.as_ref().unwrap();
        let donor = empty.compensation.as_mut().unwrap();
        let index = donor.graph.track_index(probe_track).unwrap();
        let crate::signal_graph::TrackOutput::Main { edge } = donor.graph.tracks[index].output
        else {
            panic!("direct main route");
        };
        assert!(target.can_copy_from(donor, Some(fresh)));
        donor.delays.begin_transaction().unwrap();
        donor.edge(edge, [1.0, 0.0]).unwrap();
        donor.delays.commit_transaction().unwrap();
        assert!(!target.can_copy_from(donor, Some(fresh)));
        donor.delays.begin_transaction().unwrap();
        let mut pending = [[0.0; 2]; 19];
        donor.edge_block(edge, &mut pending).unwrap();
        donor.delays.commit_transaction().unwrap();
        assert!(
            pending.contains(&[1.0, 0.0]),
            "refusal must preserve delayed PCM"
        );
    }
    candidate
        .inherit_state(&mut empty)
        .expect("install fresh second generator during play");
    assert_eq!(candidate.performance_frame(), 64);

    #[derive(Default)]
    struct Sources(Vec<(u64, hex_lattice::foreign::ForeignNote)>);
    impl ForeignProcessors for Sources {
        fn process_segment(
            &mut self,
            _: ForeignProcessorNode<'_>,
            _: usize,
            _: &mut [Frame],
            _: Option<&dyn hex_lattice::NativeInstrumentClock>,
        ) -> Result<(), DeviceContractError> {
            Err(DeviceContractError::ForeignProcessingFailed)
        }
        fn process_segment_with_notes(
            &mut self,
            node: ForeignProcessorNode<'_>,
            _: usize,
            _: &mut [Frame],
            _: &[hex_lattice_contract::ForeignParameterPoint],
            notes: &[hex_lattice::foreign::ForeignNote],
            _: Option<&dyn hex_lattice::NativeInstrumentClock>,
        ) -> Result<(), DeviceContractError> {
            self.0
                .extend(notes.iter().map(|note| (node.device_id, *note)));
            Ok(())
        }
        fn reject_callback(&mut self) {}
    }
    let mut sources = Sources::default();
    candidate
        .render_with_foreign_processors(&mut [[0.0; 2]; 256], None, None, None, &mut sources)
        .unwrap();
    assert_eq!(candidate.performance_frame(), 320);
    assert_eq!(sources.0.len(), 2);
    assert!(
        sources
            .0
            .iter()
            .all(|(device, note)| *device == second.device_id() && note.pitch == 67)
    );
    assert!(sources.0[0].1.kind == On && sources.0[1].1.kind == Off);
    let mut rest = vec![[0.0; 2]; 24_001 - 320];
    sources.0.clear();
    candidate
        .render_with_foreign_processors(&mut rest, None, None, None, &mut sources)
        .unwrap();
    assert_eq!(
        sources.0,
        [(
            first.device_id(),
            hex_lattice::foreign::ForeignNote {
                kind: Off,
                value: 0,
                ..first_note
            }
        )]
    );
}

#[test]
fn silent_group_child_edit_keeps_a_hosted_instrument_gate_and_compensated_pcm() {
    for partition in [1, 257] {
        let (mut editor, first) = fixture_with_duration(BeatTime::from_ratio(1, 50).unwrap());
        let track = editor.project().tracks()[0].id();
        let Created::Track(group) = editor
            .execute(Command::from(hex_project::TrackCommand::GroupTracks {
                tracks: hex_project::TrackSelectionIds::new(&[track]).unwrap(),
                name: "group".into(),
            }))
            .unwrap()
        else {
            panic!("group");
        };
        let original = prepare(&editor, first, true).unwrap();
        assert_eq!(original.arrangement().main_latency_frames(), 19);
        let mut playing = SessionPlayback::new(Arc::clone(&original)).unwrap();
        let mut reference = SessionPlayback::new(original).unwrap();
        let mut endpoint = NoteEndpoint {
            instrument_sample: 0.25,
            ..Default::default()
        };
        let mut reference_endpoint = NoteEndpoint {
            instrument_sample: 0.25,
            ..Default::default()
        };
        playing.apply(SessionPlaybackCommand::Play).unwrap();
        reference.apply(SessionPlaybackCommand::Play).unwrap();
        let mut warm = [[0.0; 2]; 32];
        endpoint.render(&mut playing, &mut warm).unwrap();
        reference_endpoint
            .render(&mut reference, &mut [[0.0; 2]; 32])
            .unwrap();
        let [(_, onset)] = endpoint.notes.as_slice() else {
            panic!("one original note-on");
        };
        assert!(onset.kind == On && warm[31] == [0.25; 2]);
        let onset = *onset;
        let Created::Track(empty) = editor
            .execute(Command::from(hex_project::TrackCommand::InsertTrack {
                name: "empty".into(),
                before_track: Some(track),
            }))
            .unwrap()
        else {
            panic!("track");
        };
        assert_eq!(
            editor.project().track(empty).unwrap().parent_group(),
            Some(group)
        );
        let mut released = 0;
        for removed in [false, true] {
            if removed {
                editor
                    .execute(Command::from(hex_project::TrackCommand::RemoveTrack(empty)))
                    .unwrap();
            }
            let mut next = SessionPlayback::new(prepare(&editor, first, true).unwrap()).unwrap();
            next.try_inherit_state_from(&mut playing)
                .expect("unchanged hosted gate and clock must admit a silent child edit");
            let mut actual = [[0.0; 2]; 257];
            let mut expected = actual;
            for (actual, expected) in actual
                .chunks_mut(partition)
                .zip(expected.chunks_mut(partition))
            {
                endpoint.render(&mut next, actual).unwrap();
                reference_endpoint.render(&mut reference, expected).unwrap();
                assert_eq!(actual, expected, "partition {partition}, removed {removed}");
                assert_eq!(endpoint.notes, reference_endpoint.notes);
                for &(_, note) in &endpoint.notes {
                    assert!(removed && note.kind == Off && note.note_id == onset.note_id);
                    released += 1;
                }
            }
            assert_eq!(next.performance_frame(), reference.performance_frame());
            playing = next;
        }
        assert_eq!(released, 1);
    }
}

#[test]
fn vst3_instrument_prepares_exact_generator_and_authored_notes() {
    let (editor, identity) = fixture();
    assert!(matches!(
        prepare(&editor, identity, false),
        Err(Invalid(
            "vst3 instrument worker binding or processing role differs"
        ))
    ));
    let revision = prepare(&editor, identity, true).unwrap();
    let track = &revision.arrangement().tracks()[0];
    let node = track.foreign_instrument.as_ref().unwrap();
    assert_eq!(node.owner, identity.owner());
    assert_eq!(node.device_id, identity.device_id());
    assert_eq!(node.algorithmic_latency_frames(), Some(19));
    assert_eq!(track.instrument_latency, Some(19));
    let mut notes = Vec::new();
    track
        .for_each_mutable_midi_span(0, 1, |span| {
            notes.push((
                span.start,
                span.gate_end,
                span.channel,
                span.pitch,
                span.velocity,
            ));
        })
        .unwrap();
    assert_eq!(notes, [(0, 24_000, 2, 60, 101)]);
    assert_eq!(revision.arrangement().main_latency_frames(), 19);
    let playback = crate::playback::Playback::from_prepared(revision);
    let nodes: Vec<_> = playback.foreign_nodes_on_control().collect();
    assert_eq!(nodes.len(), 1);
    assert_eq!(nodes[0].device_id, identity.device_id());
    let mut bindings = Vec::new();
    playback.visit_foreign_runtime_bindings(&mut |binding| bindings.push(binding.unwrap()));
    assert_eq!(bindings[0].instance, identity.device_id());
}

#[derive(Default)]
struct NoteEndpoint {
    notes: Vec<(usize, hex_lattice::foreign::ForeignNote)>,
    next_offset: usize,
    segments: usize,
    fail_at: Option<usize>,
    rejected: bool,
    instrument_sample: f32,
    last_bypassed: Option<bool>,
    effect: Option<Borrowed>,
}

impl ForeignProcessors for NoteEndpoint {
    fn process_segment(
        &mut self,
        node: ForeignProcessorNode<'_>,
        offset: usize,
        frames: &mut [Frame],
        clock: Option<&dyn hex_lattice::NativeInstrumentClock>,
    ) -> Result<(), DeviceContractError> {
        self.effect
            .as_mut()
            .expect("only the hosted effect uses this endpoint")
            .process_segment(node, offset, frames, clock)
    }

    fn process_segment_with_notes(
        &mut self,
        node: ForeignProcessorNode<'_>,
        offset: usize,
        frames: &mut [Frame],
        _: &[hex_lattice_contract::ForeignParameterPoint],
        notes: &[hex_lattice::foreign::ForeignNote],
        clock: Option<&dyn hex_lattice::NativeInstrumentClock>,
    ) -> Result<(), DeviceContractError> {
        assert_eq!(offset, self.next_offset);
        assert!(!frames.is_empty() && frames.iter().all(|frame| *frame == [0.0; 2]));
        assert_eq!(node.prepared.binding().unwrap().instance, node.device_id);
        assert!(clock.unwrap().transport_is_running().is_some());
        self.segments += 1;
        self.next_offset += frames.len();
        self.last_bypassed = Some(node.bypassed);
        self.notes.extend(notes.iter().map(|note| {
            let local = usize::from(note.frame);
            assert!(local < frames.len(), "note frame offset must fit segment");
            (
                offset + local,
                hex_lattice::foreign::ForeignNote { frame: 0, ..*note },
            )
        }));
        if self
            .fail_at
            .is_some_and(|at| at >= offset && at < offset + frames.len())
        {
            return Err(DeviceContractError::ForeignProcessingFailed);
        }
        frames.fill(
            [if node.bypassed {
                0.0
            } else {
                self.instrument_sample
            }; 2],
        );
        Ok(())
    }

    fn reject_callback(&mut self) {
        self.rejected = true;
    }
}

impl NoteEndpoint {
    fn render(
        &mut self,
        playback: &mut SessionPlayback,
        frames: &mut [Frame],
    ) -> Result<(), SessionPlaybackError> {
        self.next_offset = 0;
        self.segments = 0;
        self.notes.clear();
        if let Some(effect) = &mut self.effect {
            effect.next_offset = 0;
        }
        playback.render_with_foreign_processors(frames, None, None, None, self)
    }
}

#[test]
fn paused_vst3_instrument_preserves_downstream_arrangement_pcm() {
    use crate::live_keyboard_runtime::ComputerKeyboardInput;
    use crate::playback::{Playback, PlaybackCommand};

    let (mut editor, identity) = fixture();
    let track = editor.project().tracks()[0].id();
    let Created::Imported { asset, .. } = editor
        .execute(Command::from(
            hex_project::ClipCommand::ImportPreparedAudioTrack {
                name: "audio".into(),
                path: "pause-marker.wav".into(),
                source_sample_rate: 48_000,
                source_frames: 1024,
                playback_frames: 1024,
                conversion_version: hex_project::IDENTITY_CONVERSION,
            },
        ))
        .unwrap()
    else {
        panic!("audio marker")
    };
    let mut samples = vec![[0.0; 2]; 1024];
    samples[253] = [0.25, -0.5];
    let media =
        std::collections::BTreeMap::from([(asset, crate::Audio::new(48_000, samples).unwrap())]);
    let revision =
        prepare_instruments_with_media(&editor, identity, None, true, 1, &media).unwrap();
    assert_eq!(revision.arrangement().main_latency_frames(), 19);

    for partition in [1, 257] {
        let mut paused = Playback::try_from_prepared_with_session(Arc::clone(&revision)).unwrap();
        let mut reference =
            Playback::try_from_prepared_with_session(Arc::clone(&revision)).unwrap();
        let keys = Arc::new(ComputerKeyboardInput::default());
        paused
            .prepare_computer_keyboard(editor.project(), track, Arc::clone(&keys))
            .unwrap();
        paused.prepare_resident_paused_source_monitor(None).unwrap();
        let mut endpoint = NoteEndpoint {
            instrument_sample: 0.125,
            ..Default::default()
        };
        let mut reference_endpoint = NoteEndpoint {
            instrument_sample: 0.125,
            ..Default::default()
        };
        let render = |player: &mut Playback, endpoint: &mut NoteEndpoint, pcm: &mut [Frame]| {
            endpoint.next_offset = 0;
            endpoint.notes.clear();
            player
                .render_with_foreign_processors(pcm, None, None, None, endpoint)
                .unwrap();
        };
        for (player, endpoint) in [
            (&mut paused, &mut endpoint),
            (&mut reference, &mut reference_endpoint),
        ] {
            player.apply(PlaybackCommand::Play);
            render(player, endpoint, &mut [[0.0; 2]; 257]);
            player.apply(PlaybackCommand::Pause);
        }
        let [(0, original)] = endpoint.notes[..] else {
            panic!("authored onset")
        };
        assert!(original.kind == On && original.pitch == 60);
        keys.set_key(0, Some((67, 100, 1))).unwrap();
        let mut pcm = [[0.0; 2]; 257];
        let mut events = Vec::new();
        for (index, block) in pcm.chunks_mut(partition).enumerate() {
            render(&mut paused, &mut endpoint, block);
            events.extend(
                endpoint
                    .notes
                    .iter()
                    .map(|(offset, note)| (index * partition + offset, *note)),
            );
        }
        let [(0, off), (7, on)] = events[..] else {
            panic!("one authored release and the next native-quantum live onset: {events:?}");
        };
        assert!(off.kind == Off && off.note_id == original.note_id);
        assert!(on.kind == On && on.pitch == 67 && on.note_id != original.note_id);
        assert_eq!(paused.position(), 257);
        assert!(pcm.iter().any(|frame| *frame != [0.0; 2]));
        let mut resumed = [[0.0; 2]; 19];
        let mut expected = resumed;
        paused.apply(PlaybackCommand::Play);
        reference.apply(PlaybackCommand::Play);
        render(&mut paused, &mut endpoint, &mut resumed);
        render(&mut reference, &mut reference_endpoint, &mut expected);
        assert!(
            endpoint.notes.is_empty(),
            "the retained source must not chase the old onset"
        );
        assert_eq!(expected[15][0] - expected[15][1], 0.75);
        assert_eq!(resumed, expected, "partition {partition}");
        assert!(pcm.iter().all(|frame| frame[0] == frame[1]));
    }
}

#[test]
fn finite_bounce_requires_an_explicit_foreign_instrument_renderer() {
    let (editor, identity) = fixture();
    let revision = prepare(&editor, identity, true).unwrap();
    assert!(
        SessionPlayback::new_finite_arrangement_bounce(Arc::clone(&revision), None, 8).is_err()
    );
    assert!(revision.arrangement_bounce_requires_preroll());
    let mut playback =
        SessionPlayback::new_finite_arrangement_bounce_with_foreign(revision, None, 8).unwrap();
    playback.apply(SessionPlaybackCommand::Play).unwrap();
    let mut endpoint = NoteEndpoint::default();
    endpoint.render(&mut playback, &mut [[0.0; 2]; 8]).unwrap();
    let [(offset, note)] = endpoint.notes.as_slice() else {
        panic!("expected one authored MIDI note");
    };
    assert_eq!((*offset, note.frame, note.pitch, note.kind), (0, 0, 60, On));
}

#[test]
fn linear_foreign_export_requires_a_renderer_and_delivers_authored_notes() {
    use crate::native_device_resources::{PreparedDeviceResources, ResidentDeviceAssets};
    use std::sync::atomic::AtomicBool;

    let (mut editor, identity) = fixture();
    editor
        .execute(Command::from(hex_project::TrackCommand::SetLoopRegion {
            start: 0,
            end: 1024,
            enabled: true,
        }))
        .unwrap();
    let revision = prepare(&editor, identity, true).unwrap();
    assert!(SessionPlayback::new_linear_arrangement_export(Arc::clone(&revision)).is_err());
    let resources = PreparedDeviceResources::prepare_on_control(
        &ResidentDeviceAssets::default(),
        editor.project(),
        1_000_000,
        &AtomicBool::new(false),
    )
    .unwrap();
    assert!(
        SessionPlayback::new_linear_arrangement_export_with_foreign(
            Arc::clone(&revision),
            Some(&resources),
        )
        .is_err()
    );
    let mut without_renderer =
        SessionPlayback::new_linear_arrangement_export_with_foreign(Arc::clone(&revision), None)
            .unwrap();
    without_renderer
        .apply(SessionPlaybackCommand::Play)
        .unwrap();
    assert!(without_renderer.render(&mut [[0.0; 2]; 8]).is_err());

    let mut playback =
        SessionPlayback::new_linear_arrangement_export_with_foreign(revision, None).unwrap();
    assert!(playback.is_linear_arrangement_export());
    playback.apply(SessionPlaybackCommand::Play).unwrap();
    let mut endpoint = NoteEndpoint::default();
    endpoint.render(&mut playback, &mut [[0.0; 2]; 8]).unwrap();
    let [(offset, note)] = endpoint.notes.as_slice() else {
        panic!("expected one authored MIDI note");
    };
    assert_eq!((*offset, note.frame, note.pitch, note.kind), (0, 0, 60, On));
    playback.apply(SessionPlaybackCommand::Seek(1023)).unwrap();
    endpoint.render(&mut playback, &mut [[0.0; 2]; 8]).unwrap();
    assert_eq!(playback.arrangement_frame(), 1031);
    let long_frame = MAX_FINITE_BOUNCE_FRAMES + 1;
    playback
        .apply(SessionPlaybackCommand::Seek(long_frame))
        .unwrap();
    endpoint.render(&mut playback, &mut [[0.0; 2]; 8]).unwrap();
    assert_eq!(playback.arrangement_frame(), long_frame + 8);
}

#[test]
fn vst_note_audition_sends_a_finite_exact_velocity_chord_once() {
    use crate::{
        live_keyboard_runtime::{ComputerKeyboardInput, KeyboardActivationClock},
        playback::Playback,
    };
    let (editor, identity) = fixture();
    let project = editor.project();
    let track = project.tracks()[0].id();
    let revision = prepare(&editor, identity, true).unwrap();
    let clock = Arc::new(KeyboardActivationClock::default());
    let input = Arc::new(
        ComputerKeyboardInput::with_output_activation(clock)
            .unwrap()
            .with_note_audition(&[(60, 37), (64, 93)], 8)
            .unwrap(),
    );
    let mut playback = Playback::from_prepared(Arc::clone(&revision));
    playback
        .prepare_computer_keyboard(project, track, Arc::clone(&input))
        .unwrap();
    let mut endpoint = NoteEndpoint::default();
    let mut output = [[0.0; 2]; 8];
    endpoint.next_offset = 0;
    playback
        .render_with_foreign_processors(&mut output, None, None, None, &mut endpoint)
        .unwrap();
    assert!(endpoint.notes.is_empty());
    input.trigger_note_audition().unwrap();
    endpoint.next_offset = 0;
    playback
        .render_with_foreign_processors(&mut output, None, None, None, &mut endpoint)
        .unwrap();
    let onsets = endpoint.notes.clone();
    assert_eq!(onsets.len(), 2);
    assert_eq!(
        (onsets[0].1.pitch, onsets[0].1.value, onsets[0].1.kind),
        (60, 37, On)
    );
    assert_eq!(
        (onsets[1].1.pitch, onsets[1].1.value, onsets[1].1.kind),
        (64, 93, On)
    );
    assert!(input.note_audition_finished());
    endpoint.next_offset = 0;
    endpoint.notes.clear();
    playback
        .render_with_foreign_processors(&mut output, None, None, None, &mut endpoint)
        .unwrap();
    assert_eq!(endpoint.notes.len(), 2);
    for (release, onset) in endpoint.notes.iter().zip(&onsets) {
        assert!(release.1.kind == Off);
        assert_eq!(release.1.note_id, onset.1.note_id);
    }
    let mut replacement = Playback::from_prepared(revision);
    replacement
        .prepare_computer_keyboard(project, track, Arc::clone(&input))
        .unwrap();
    endpoint.next_offset = 0;
    endpoint.notes.clear();
    replacement
        .render_with_foreign_processors(&mut output, None, None, None, &mut endpoint)
        .unwrap();
    assert!(endpoint.notes.is_empty(), "a completed bank cannot replay");
}

#[test]
fn vst_audition_rolls_back_failed_audio_and_keeps_gate_across_handoff() {
    use crate::{
        live_keyboard_runtime::{ComputerKeyboardInput, KeyboardActivationClock},
        playback::Playback,
    };
    let (editor, identity) = fixture();
    let project = editor.project();
    let track = project.tracks()[0].id();
    let revision = prepare(&editor, identity, true).unwrap();
    let clock = Arc::new(KeyboardActivationClock::default());
    let input = Arc::new(
        ComputerKeyboardInput::with_output_activation(clock)
            .unwrap()
            .with_note_audition(&[(60, 37)], 8)
            .unwrap(),
    );
    let mut playback = Playback::from_prepared(Arc::clone(&revision));
    playback
        .prepare_computer_keyboard(project, track, Arc::clone(&input))
        .unwrap();
    input.trigger_note_audition().unwrap();
    let mut endpoint = NoteEndpoint {
        fail_at: Some(1),
        ..Default::default()
    };
    let mut output = [[1.0; 2]; 4];
    assert!(
        playback
            .render_with_foreign_processors(&mut output, None, None, None, &mut endpoint)
            .is_err()
    );
    assert!(endpoint.rejected);
    assert_eq!(output, [[0.0; 2]; 4]);
    assert!(!input.note_audition_finished());
    endpoint.fail_at = None;
    endpoint.next_offset = 0;
    endpoint.notes.clear();
    playback
        .render_with_foreign_processors(&mut output, None, None, None, &mut endpoint)
        .unwrap();
    let [(0, onset)] = endpoint.notes.as_slice() else {
        panic!("retry must admit the onset once")
    };
    let onset = *onset;
    assert!(onset.kind == On && onset.pitch == 60 && onset.value == 37);
    assert!(!input.note_audition_finished());
    let mut replacement = Playback::from_prepared(revision);
    replacement
        .prepare_computer_keyboard_for_controller_activation(project, track, Arc::clone(&input))
        .unwrap();
    replacement
        .try_inherit_runtime_in_control_context(&mut playback, Some(1), Some(1))
        .unwrap();
    endpoint.next_offset = 0;
    endpoint.notes.clear();
    endpoint.fail_at = Some(3);
    assert!(
        replacement
            .render_with_foreign_processors(&mut output, None, None, None, &mut endpoint)
            .is_err()
    );
    assert!(
        !input.note_audition_finished(),
        "a rejected render must not consume gate time"
    );
    endpoint.fail_at = None;
    endpoint.next_offset = 0;
    endpoint.notes.clear();
    replacement
        .render_with_foreign_processors(&mut output, None, None, None, &mut endpoint)
        .unwrap();
    assert!(
        endpoint.notes.is_empty(),
        "handoff must retain the held note"
    );
    assert!(input.note_audition_finished());
    endpoint.next_offset = 0;
    endpoint.notes.clear();
    replacement
        .render_with_foreign_processors(&mut output, None, None, None, &mut endpoint)
        .unwrap();
    let [(0, release)] = endpoint.notes.as_slice() else {
        panic!("bounded gate must release")
    };
    assert!(release.kind == Off && release.note_id == onset.note_id);
}

#[test]
fn vst_audition_cancel_releases_the_original_note() {
    use crate::{live_keyboard_runtime::ComputerKeyboardInput, playback::Playback};
    let (editor, identity) = fixture();
    let project = editor.project();
    let track = project.tracks()[0].id();
    let input = Arc::new(
        ComputerKeyboardInput::default()
            .with_note_audition(&[(61, 41)], 100)
            .unwrap(),
    );
    let mut playback = Playback::from_prepared(prepare(&editor, identity, true).unwrap());
    playback
        .prepare_computer_keyboard(project, track, Arc::clone(&input))
        .unwrap();
    input.trigger_note_audition().unwrap();
    let mut endpoint = NoteEndpoint::default();
    let mut output = [[0.0; 2]; 8];
    playback
        .render_with_foreign_processors(&mut output, None, None, None, &mut endpoint)
        .unwrap();
    let [(0, onset)] = endpoint.notes.as_slice() else {
        panic!("audition onset")
    };
    let onset = *onset;
    input.cancel();
    endpoint.next_offset = 0;
    endpoint.notes.clear();
    playback
        .render_with_foreign_processors(&mut output, None, None, None, &mut endpoint)
        .unwrap();
    let [(0, release)] = endpoint.notes.as_slice() else {
        panic!("cancellation release")
    };
    assert!(release.kind == Off && release.note_id == onset.note_id);
}

#[test]
fn computer_keyboard_uses_the_same_worker_while_stopped_playing_and_rearmed_after_stop() {
    use crate::{
        live_keyboard_runtime::{ComputerKeyboardInput, KeyboardActivationClock},
        playback::{Playback, PlaybackCommand},
    };
    let (editor, identity) = fixture();
    let project = editor.project();
    let track = project.tracks()[0].id();
    let revision = prepare(&editor, identity, true).unwrap();
    let clock = Arc::new(KeyboardActivationClock::default());
    let keys = Arc::new(ComputerKeyboardInput::with_output_activation(Arc::clone(&clock)).unwrap());
    let mut playback = Playback::from_prepared(Arc::clone(&revision));
    playback
        .prepare_computer_keyboard(project, track, Arc::clone(&keys))
        .unwrap();
    let mut endpoint = NoteEndpoint::default();
    let mut render = |playback: &mut Playback, count: usize| {
        endpoint.next_offset = 0;
        endpoint.notes.clear();
        playback
            .render_with_foreign_processors(
                &mut [[0.; 2]; 8][..count],
                None,
                None,
                None,
                &mut endpoint,
            )
            .unwrap();
        endpoint.notes.clone()
    };

    keys.set_key(0, Some((67, 100, 1))).unwrap();
    let [(0, first)] = render(&mut playback, 2)[..] else {
        panic!("stopped note-on")
    };
    assert!(first.kind == On && first.pitch == 67 && first.channel == 0);
    playback.apply(PlaybackCommand::Play);
    let [(0, authored)] = render(&mut playback, 6)[..] else {
        panic!("authored note-on")
    };
    assert!(authored.kind == On && authored.pitch == 60 && authored.note_id != first.note_id);

    let mut next = Playback::from_prepared(revision);
    next.prepare_computer_keyboard_for_controller_activation(project, track, Arc::clone(&keys))
        .unwrap();
    next.try_inherit_runtime_in_control_context(&mut playback, Some(1), Some(1))
        .unwrap();
    assert!(render(&mut next, 8).is_empty());
    keys.set_key(0, None).unwrap();
    let [(0, release)] = render(&mut next, 8)[..] else {
        panic!("key release")
    };
    assert!(release.kind == Off && release.note_id == first.note_id);

    keys.set_key(0, Some((68, 100, 2))).unwrap();
    let [(0, held)] = render(&mut next, 8)[..] else {
        panic!("held key")
    };
    clock.revoke_reserved_prefix();
    keys.ensure_output_activation_on_control().unwrap();
    keys.set_key(1, Some((69, 100, 3))).unwrap();
    next.apply_priority_stop(&clock);
    let [(0, authored_off), (0, held_off), (0, fresh)] = render(&mut next, 8)[..] else {
        panic!("stop and fresh epoch")
    };
    assert!(authored_off.kind == Off && authored_off.note_id == authored.note_id);
    assert!(held_off.kind == Off && held_off.note_id == held.note_id);
    assert!(fresh.kind == On && fresh.pitch == 69 && fresh.note_id != held.note_id);
    keys.cancel();
    let [(0, release)] = render(&mut next, 8)[..] else {
        panic!("cancel release")
    };
    assert!(release.kind == Off && release.note_id == fresh.note_id);
}

#[test]
fn live_audition_releases_only_its_own_vst_occurrence() {
    use crate::{
        live_keyboard_runtime::{ComputerKeyboardInput, LiveNoteEvent},
        playback::Playback,
    };
    let (editor, identity) = fixture();
    let project = editor.project();
    let track = project.tracks()[0].id();
    let revision = prepare(&editor, identity, true).unwrap();
    let input = Arc::new(ComputerKeyboardInput::default().with_live_notes().unwrap());
    let mut playback = Playback::from_prepared(revision);
    playback
        .prepare_computer_keyboard(project, track, Arc::clone(&input))
        .unwrap();
    let queue = input.live_notes().unwrap();
    let activation = input.begin_live_notes_activation_on_control().unwrap();
    queue
        .publish(
            activation,
            LiveNoteEvent::NoteOn {
                channel: 0,
                pitch: 60,
                velocity: 93,
            },
        )
        .unwrap();
    input
        .trigger_live_note_audition_on_control(&[(60, 37)], 4)
        .unwrap();
    let mut endpoint = NoteEndpoint::default();
    let mut render = || {
        endpoint.next_offset = 0;
        endpoint.notes.clear();
        playback
            .render_with_foreign_processors(&mut [[0.; 2]; 8], None, None, None, &mut endpoint)
            .unwrap();
        endpoint.notes.clone()
    };

    let [(_, preview), (_, hardware)] = render()[..] else {
        panic!("preview and live onsets");
    };
    assert!(preview.kind == On && preview.value == 37);
    assert!(hardware.kind == On && hardware.value == 93 && hardware.note_id != preview.note_id);
    let [(_, released)] = render()[..] else {
        panic!("only the preview expires");
    };
    assert!(released.kind == Off && released.note_id == preview.note_id);

    input
        .trigger_live_note_audition_on_control(&[(60, 37)], 32)
        .unwrap();
    let [(_, replacement)] = render()[..] else {
        panic!("fresh preview");
    };
    assert!(replacement.kind == On && replacement.note_id != preview.note_id);
    input.cancel_live_note_audition_on_control();
    queue
        .publish(
            activation,
            LiveNoteEvent::NoteOff {
                channel: 0,
                pitch: 60,
                velocity: 41,
            },
        )
        .unwrap();
    let [(_, cancelled), (_, off)] = render()[..] else {
        panic!("each input releases its own occurrence");
    };
    assert!(cancelled.kind == Off && cancelled.note_id == replacement.note_id);
    assert!(off.kind == Off && off.note_id == hardware.note_id && off.value == 41);
    assert!(queue.same_current_activation(activation));
}

#[test]
fn vst_live_audition_input_retriggers_across_dragged_pitches_without_repreparing() {
    use crate::{
        live_keyboard_runtime::{ComputerKeyboardInput, KeyboardActivationClock},
        playback::Playback,
    };
    let (editor, identity) = fixture();
    let project = editor.project();
    let track = project.tracks()[0].id();
    let revision = prepare(&editor, identity, true).unwrap();
    let clock = Arc::new(KeyboardActivationClock::default());
    let input = Arc::new(
        ComputerKeyboardInput::with_output_activation(Arc::clone(&clock))
            .unwrap()
            .with_live_audition()
            .unwrap(),
    );
    let mut playback = Playback::from_prepared(revision);
    playback
        .prepare_computer_keyboard(project, track, Arc::clone(&input))
        .unwrap();
    let mut endpoint = NoteEndpoint::default();
    let mut render = || {
        endpoint.next_offset = 0;
        endpoint.notes.clear();
        playback
            .render_with_foreign_processors(&mut [[0.; 2]; 8], None, None, None, &mut endpoint)
            .unwrap();
        endpoint.notes.clone()
    };

    // Prepared root stays completely silent until triggered.
    assert!(render().is_empty());

    // Initial click triggers immediately.
    input
        .trigger_live_note_audition_on_control(&[(60, 80)], 32)
        .unwrap();
    let [(_, first)] = render()[..] else {
        panic!("expected initial click onset");
    };
    assert!(first.kind == On && first.pitch == 60 && first.value == 80);

    // Dragging to a new pitch releases the prior note and sounds the new pitch on the same root.
    input
        .trigger_live_note_audition_on_control(&[(64, 80)], 32)
        .unwrap();
    let [(_, released_first), (_, second)] = render()[..] else {
        panic!("expected release of prior pitch and onset of new pitch");
    };
    assert!(released_first.kind == Off && released_first.note_id == first.note_id);
    assert!(second.kind == On && second.pitch == 64 && second.value == 80);

    // Explicit cancellation releases the active pitch cleanly.
    input.cancel_live_note_audition_on_control();
    let [(_, released_second)] = render()[..] else {
        panic!("expected cancel release");
    };
    assert!(released_second.kind == Off && released_second.note_id == second.note_id);
    assert!(render().is_empty());
}

#[test]
fn hardware_midi_keeps_ordered_taps_exact_release_and_activation_scope() {
    use crate::{
        live_keyboard_runtime::{ComputerKeyboardInput, KeyboardActivationClock, LiveNoteEvent},
        playback::{Playback, PlaybackCommand},
    };
    let (editor, identity) = fixture();
    let project = editor.project();
    let track = project.tracks()[0].id();
    let revision = prepare(&editor, identity, true).unwrap();
    let clock = Arc::new(KeyboardActivationClock::default());
    let keys = Arc::new(
        ComputerKeyboardInput::with_output_activation(Arc::clone(&clock))
            .unwrap()
            .with_live_notes()
            .unwrap(),
    );
    let mut playback = Playback::from_prepared(revision);
    playback
        .prepare_computer_keyboard(project, track, Arc::clone(&keys))
        .unwrap();
    let queue = keys.live_notes().unwrap();
    let mut activation = keys.begin_live_notes_activation_on_control().unwrap();
    let on = LiveNoteEvent::NoteOn {
        channel: 2,
        pitch: 60,
        velocity: 93,
    };
    let off = LiveNoteEvent::NoteOff {
        channel: 2,
        pitch: 60,
        velocity: 41,
    };
    let mut endpoint = NoteEndpoint::default();
    let mut render = |playback: &mut Playback, fail_at| {
        endpoint.next_offset = 0;
        endpoint.notes.clear();
        endpoint.fail_at = fail_at;
        let result = playback.render_with_foreign_processors(
            &mut [[0.; 2]; 8],
            None,
            None,
            None,
            &mut endpoint,
        );
        (result, endpoint.notes.clone())
    };

    let pressure = |channel| LiveNoteEvent::PolyPressure {
        channel,
        pitch: 60,
        value: 64,
    };
    keys.set_key(0, Some((60, 100, 1))).unwrap();
    for event in [on, pressure(0), pressure(2), off, pressure(2)] {
        queue.publish(activation, event).unwrap();
    }
    let (result, notes) = render(&mut playback, None);
    result.unwrap();
    let [(0, key), (0, onset), (2, aftertouch), (3, release)] = notes.as_slice() else {
        panic!("expected key, hardware onset, pressure and release, got {notes:?}");
    };
    assert!(key.kind == On && key.channel == 0 && key.note_id != onset.note_id);
    assert!(onset.kind == On && onset.channel == 2 && onset.pitch == 60 && onset.value == 93);
    assert_eq!(aftertouch.kind, PolyPressure);
    assert_eq!(aftertouch.note_id, onset.note_id);
    assert_eq!(
        (aftertouch.channel, aftertouch.pitch, aftertouch.value),
        (2, 60, 64)
    );
    assert!(aftertouch.is_live);
    assert!(release.kind == Off && release.note_id == onset.note_id && release.value == 41);
    assert!(queue.snapshot().unwrap().is_empty());

    queue.publish(activation, on).unwrap();
    let (result, notes) = render(&mut playback, None);
    result.unwrap();
    let [(0, held)] = notes.as_slice() else {
        panic!("expected held hardware note")
    };
    queue.cancel_activation(activation).unwrap();
    activation = keys.begin_live_notes_activation_on_control().unwrap();
    queue.publish(activation, pressure(2)).unwrap();
    queue.publish(activation, on).unwrap();
    let (result, notes) = render(&mut playback, None);
    result.unwrap();
    let [(0, old), (1, fresh)] = notes.as_slice() else {
        panic!("expected scoped reconnect")
    };
    assert!(old.kind == Off && old.note_id == held.note_id);
    assert!(fresh.kind == On && fresh.note_id != held.note_id);

    playback.apply(PlaybackCommand::Play);
    let (result, notes) = render(&mut playback, None);
    result.unwrap();
    let [(0, authored)] = notes.as_slice() else {
        panic!("expected one authored note alongside the held inputs");
    };
    assert!(
        authored.kind == On && authored.note_id != fresh.note_id && authored.note_id != key.note_id
    );
    clock.revoke_reserved_prefix();
    playback.apply_priority_stop(&clock);
    let (result, notes) = render(&mut playback, None);
    result.unwrap();
    assert_eq!(notes.len(), 3);
    assert!(
        notes
            .iter()
            .any(|(_, note)| note.kind == Off && note.note_id == key.note_id)
    );
    assert!(
        notes
            .iter()
            .any(|(_, note)| note.kind == Off && note.note_id == fresh.note_id)
    );
    assert!(
        notes
            .iter()
            .any(|(_, note)| note.kind == Off && note.note_id == authored.note_id)
    );
    keys.ensure_output_activation_on_control().unwrap();
    queue.publish(activation, on).unwrap(); // The old input epoch stays fenced.
    let (result, notes) = render(&mut playback, None);
    result.unwrap();
    assert!(notes.is_empty());

    let fresh_activation = keys.begin_live_notes_activation_on_control().unwrap();
    queue.publish(fresh_activation, on).unwrap();
    assert!(render(&mut playback, Some(1)).0.is_err());
    assert_eq!(queue.snapshot().unwrap().events(), &[on]);
}

fn session_held_note_fixture() -> (Arc<PreparedRevision>, hex_project::ClipId) {
    let (editor, identity, clip) = session_held_note_project();
    (prepare(&editor, identity, true).unwrap(), clip)
}

fn session_held_note_project() -> (Editor, ProcessorInstanceIdentity, hex_project::ClipId) {
    let (mut editor, identity) = fixture();
    let track = editor.project().tracks()[0].id();
    let Created::Scene(scene) = editor
        .execute(Command::from(hex_project::ClipCommand::AddScene {
            name: "session".into(),
        }))
        .unwrap()
    else {
        panic!("scene")
    };
    let Created::SessionClip(clip) = editor
        .execute(Command::from(
            hex_project::ClipCommand::CreateSessionMidiClip {
                track,
                scene,
                name: "notes".into(),
                source_length: BeatTime::from_ratio(1, 32).unwrap(),
            },
        ))
        .unwrap()
    else {
        panic!("clip")
    };
    editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
            clip,
            start: BeatTime::ZERO,
            duration: BeatTime::from_ratio(1, 64).unwrap(),
            pitch: 64,
            channel: 3,
            velocity: 98,
        }))
        .unwrap();
    (editor, identity, clip)
}

fn prepare_hosted_insert(
    editor: &Editor,
    instrument: ProcessorInstanceIdentity,
    owner: ProcessorChainOwner,
    device: hex_project::DeviceId,
) -> Arc<PreparedRevision> {
    let effect = BorrowedDefinition {
        binding_epoch: Some(1),
        unbounded_tail: false,
        instances: vec![(
            ProcessorInstanceIdentity::new(owner, device.value()).unwrap(),
            3,
        )],
    };
    let synth = InstrumentDefinition {
        identity: instrument,
        second: None,
        paired_move_timing: false,
        instrument_profile: true,
        epoch: 1,
    };
    let definitions: [&dyn NativeDeviceDefinition; 2] = [&synth, &effect];
    let registry = NativeDeviceRegistry::new(&definitions).unwrap();
    let prepared = PreparedRevision::prepare_with_effect_registry(
        editor.project(),
        &std::collections::BTreeMap::new(),
        Arc::new(SineTable::new()),
        None,
        &registry,
    )
    .unwrap();
    Arc::new(prepared)
}

#[test]
fn effect_insert_keeps_launched_instrument_and_session_deadline() {
    for hosted in [false, true] {
        let (mut editor, identity, clip) = session_held_note_project();
        let track = editor.project().tracks()[0].id();
        let before = prepare(&editor, identity, true).unwrap();
        let mut playing = SessionPlayback::new(Arc::clone(&before)).unwrap();
        let mut endpoint = NoteEndpoint {
            instrument_sample: 0.25,
            ..Default::default()
        };
        playing
            .apply(SessionPlaybackCommand::LaunchClip {
                clip,
                quantization: LaunchQuantization::Immediate,
            })
            .unwrap();
        playing.apply(SessionPlaybackCommand::Play).unwrap();
        endpoint.render(&mut playing, &mut [[0.0; 2]; 128]).unwrap();
        let [(0, onset)] = endpoint.notes.as_slice() else {
            panic!("one launched note")
        };
        let onset = *onset;
        assert!(onset.kind == On);
        let Created::Device(device) = editor
            .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track,
                before: None,
                state: if hosted {
                    state(19).unwrap()
                } else {
                    crate::default_native_device_state(DeviceTypeId::from_static("hex.limiter"))
                        .unwrap()
                },
            }))
            .unwrap()
        else {
            panic!("track effect")
        };
        let owner = ProcessorChainOwner::Track(track.value());
        let prepare_after = |editor: &Editor| {
            if hosted {
                prepare_hosted_insert(editor, identity, owner, device)
            } else {
                prepare(editor, identity, true).unwrap()
            }
        };
        let after = prepare_after(&editor);
        assert!(
            after.arrangement().main_latency_frames() > before.arrangement().main_latency_frames()
        );
        let mut offered = SessionPlayback::new(Arc::clone(&after)).unwrap();
        offered.handoff_policy.require_continuous_insert = true;
        assert!(matches!(
            offered.try_inherit_state_live_from(&mut playing),
            Err(SessionPlaybackError::DeviceInsertNeedsConfirmation)
        ));
        // A changed launch cannot borrow the previous held gate merely because
        // both versions also contain a latency-changing effect.
        editor
            .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
                clip,
                start: BeatTime::from_ratio(1, 64).unwrap(),
                duration: BeatTime::from_ratio(1, 128).unwrap(),
                pitch: 67,
                channel: 3,
                velocity: 98,
            }))
            .unwrap();
        let mut changed = SessionPlayback::new(prepare_after(&editor)).unwrap();
        assert!(matches!(
            changed.preview_stream_device_insert(&mut playing, 32, 128, true, &mut |_| Ok(())),
            Err(super::super::foreign_arrangement::INCOMPATIBLE_HANDOFF)
        ));
        let mut confirmed = SessionPlayback::new(after).unwrap();
        confirmed
            .preview_stream_device_insert(&mut playing, 32, 128, true, &mut |_| Ok(()))
            .expect("project the cut with the same launched instrument");
        assert_eq!(playing.performance_frame(), 128);
        endpoint.render(&mut playing, &mut [[0.0; 2]; 32]).unwrap();
        assert!(endpoint.notes.is_empty());
        playing.set_playing_at_device_insert_cut(false);
        confirmed
            .try_inherit_state_at_device_insert_cut(&mut playing)
            .expect("keep the original session gate at the actual cut");
        assert_eq!(confirmed.performance_frame(), 160);
        assert_eq!(confirmed.arrangement_frame(), 160);
        confirmed.set_playing_at_device_insert_cut(true);
        if hosted {
            let mut effect = Borrowed::new(owner, device.value());
            effect.initial_unstamped_frames = before.arrangement().main_latency_frames() as usize;
            endpoint.effect = Some(effect);
        }
        let mut wet = [[0.0; 2]; 256];
        endpoint.render(&mut confirmed, &mut wet).unwrap();
        if hosted {
            assert_eq!(endpoint.effect.as_ref().unwrap().processed, wet.len());
            assert_eq!(wet[255], [0.0625; 2]);
        }
        assert_eq!(
            endpoint.notes,
            [(
                375 - 160,
                hex_lattice::foreign::ForeignNote {
                    kind: Off,
                    value: 0,
                    ..onset
                }
            )]
        );
    }
}

#[test]
fn gain_previews_preserve_a_held_session_instrument_until_its_original_release() {
    let (mut editor, identity, clip) = session_held_note_project();
    let track = editor.project().tracks()[0].id();
    let mut playing = SessionPlayback::new(prepare(&editor, identity, true).unwrap()).unwrap();
    let mut endpoint = NoteEndpoint::default();
    playing
        .apply(SessionPlaybackCommand::LaunchClip {
            clip,
            quantization: LaunchQuantization::Immediate,
        })
        .unwrap();
    playing.apply(SessionPlaybackCommand::Play).unwrap();
    endpoint.render(&mut playing, &mut [[0.0; 2]; 128]).unwrap();
    let [(0, onset)] = endpoint.notes.as_slice() else {
        panic!("one Session onset")
    };
    let onset = *onset;
    let keys = Arc::new(crate::live_keyboard_runtime::ComputerKeyboardInput::default());
    for (i, gain) in [0.8, 0.5].into_iter().enumerate() {
        editor
            .execute(Command::from(hex_project::TrackCommand::Gain {
                track,
                gain,
            }))
            .unwrap();
        let mut next = SessionPlayback::new(prepare(&editor, identity, true).unwrap()).unwrap();
        next.foreign_arrangement
            .attach_keyboard(track, Arc::clone(&keys))
            .unwrap();
        next.try_inherit_state_live_from(&mut playing).unwrap();
        playing = next;
        endpoint.render(&mut playing, &mut [[0.0; 2]; 128]).unwrap();
        if i == 0 {
            assert!(endpoint.notes.is_empty());
        }
    }
    assert_eq!(
        endpoint.notes,
        [(
            375 - 256,
            hex_lattice::foreign::ForeignNote {
                kind: Off,
                value: 0,
                ..onset
            }
        )]
    );
}

#[test]
fn guarded_handoff_keeps_the_session_gate_deadline_only_for_the_same_midi_source() {
    let (mut editor, identity, clip) = session_held_note_project();
    let revision = prepare(&editor, identity, true).unwrap();
    let instrument = revision.arrangement().tracks()[0]
        .foreign_instrument
        .as_ref()
        .unwrap();
    let state = instrument.configuration.as_deref().unwrap();
    let binding = instrument.foreign_processor().unwrap().binding().unwrap();
    let proof = hex_lattice::ForeignConfigurationContinuation::new(identity, binding, state, state)
        .unwrap();
    let mut playing = SessionPlayback::new(Arc::clone(&revision)).unwrap();
    let mut endpoint = NoteEndpoint::default();
    playing
        .apply(SessionPlaybackCommand::LaunchClip {
            clip,
            quantization: LaunchQuantization::Immediate,
        })
        .unwrap();
    playing.apply(SessionPlaybackCommand::Play).unwrap();
    endpoint.render(&mut playing, &mut [[0.0; 2]; 16]).unwrap();
    let [(0, onset)] = endpoint.notes.as_slice() else {
        panic!("one Session note-on");
    };
    let onset = *onset;
    assert!(onset.kind == On);

    let mut ordinary =
        SessionPlayback::new(prepare_epoch(&editor, identity, true, 2).unwrap()).unwrap();
    assert!(matches!(
        ordinary.try_inherit_state_live_from(&mut playing),
        Err(super::super::foreign_arrangement::INCOMPATIBLE_HANDOFF)
    ));
    // Even byte-identical state from a separate load lacks the donor's
    // payload identity. The callback cannot authenticate it by scanning bytes.
    let (reloaded, _) = session_held_note_fixture();
    let mut changed_state = SessionPlayback::new(reloaded).unwrap();
    assert!(matches!(
        changed_state.try_inherit_state_live_from(&mut playing),
        Err(super::super::foreign_arrangement::INCOMPATIBLE_HANDOFF)
    ));
    editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
            clip,
            start: BeatTime::from_ratio(1, 64).unwrap(),
            duration: BeatTime::from_ratio(1, 128).unwrap(),
            pitch: 67,
            channel: 3,
            velocity: 98,
        }))
        .unwrap();
    let mut changed = SessionPlayback::new(prepare(&editor, identity, true).unwrap()).unwrap();
    assert!(matches!(
        changed.try_inherit_state_live_with_foreign_continuation_from(&mut playing, &proof),
        Err(super::super::foreign_arrangement::INCOMPATIBLE_HANDOFF)
    ));
    assert_eq!(playing.performance_frame(), 16);

    let mut continued = SessionPlayback::new(Arc::clone(&revision)).unwrap();
    continued
        .try_inherit_state_live_with_foreign_continuation_from(&mut playing, &proof)
        .unwrap();
    assert_eq!(continued.performance_frame(), 16);
    let remaining = 375 - 16;
    endpoint
        .render(&mut continued, &mut vec![[0.0; 2]; remaining + 1])
        .unwrap();
    assert_eq!(
        endpoint.notes,
        [(
            remaining,
            hex_lattice::foreign::ForeignNote {
                kind: Off,
                value: 0,
                ..onset
            }
        )]
    );
}

#[test]
fn live_held_session_clip_and_note_mute_release_vst3_note_at_offset_zero() {
    for mute_whole_clip in [true, false] {
        let (mut editor, identity, clip) = session_held_note_project();
        let note = editor.project().midi_source(clip).unwrap().notes()[0].id();
        let revision = prepare(&editor, identity, true).unwrap();
        let mut playing = SessionPlayback::new(revision).unwrap();
        let mut endpoint = NoteEndpoint::default();
        playing
            .apply(SessionPlaybackCommand::LaunchClip {
                clip,
                quantization: LaunchQuantization::Immediate,
            })
            .unwrap();
        playing.apply(SessionPlaybackCommand::Play).unwrap();
        endpoint.render(&mut playing, &mut [[0.0; 2]; 16]).unwrap();
        let [(0, onset)] = endpoint.notes.as_slice() else {
            panic!("one Session note-on");
        };
        let onset = *onset;
        assert_eq!(onset.kind, On);

        if mute_whole_clip {
            editor
                .execute(Command::from(hex_project::ClipCommand::SetClipActive {
                    clip,
                    active: false,
                }))
                .unwrap();
        } else {
            editor
                .execute(Command::from(
                    hex_project::MidiCommand::SetMidiNotesActive {
                        clip,
                        notes: vec![note],
                        active: false,
                    },
                ))
                .unwrap();
        }
        let mut muted = SessionPlayback::new(prepare(&editor, identity, true).unwrap()).unwrap();
        muted.try_inherit_state_live_from(&mut playing).unwrap();
        assert_eq!(muted.performance_frame(), 16);

        endpoint.render(&mut muted, &mut [[0.0; 2]; 16]).unwrap();
        assert_eq!(
            endpoint.notes,
            [(
                0,
                hex_lattice::foreign::ForeignNote {
                    kind: Off,
                    value: 0,
                    ..onset
                }
            )]
        );
        endpoint.render(&mut muted, &mut [[0.0; 2]; 384]).unwrap();
        assert!(endpoint.notes.is_empty());
    }
}

#[test]
fn session_play_from_releases_and_restarts_foreign_note_across_partitions() {
    let (revision, clip) = session_held_note_fixture();

    for block in [1, 7, 64, 128, 256, 512] {
        let mut playback = SessionPlayback::new(Arc::clone(&revision)).unwrap();
        let mut endpoint = NoteEndpoint::default();
        playback
            .apply(SessionPlaybackCommand::LaunchClip {
                clip,
                quantization: LaunchQuantization::Immediate,
            })
            .unwrap();
        playback.apply(SessionPlaybackCommand::Play).unwrap();
        endpoint.render(&mut playback, &mut [[0.0; 2]; 16]).unwrap();
        let [(0, original)] = endpoint.notes.as_slice() else {
            panic!("expected the original Session onset: {:?}", endpoint.notes)
        };
        let original = *original;
        assert!(original.kind == On && original.pitch == 64 && original.channel == 3);

        playback.play_from(12_000).unwrap();
        let mut events = Vec::new();
        let mut output = [[0.0; 2]; 400];
        let mut elapsed = 0;
        for chunk in output.chunks_mut(block) {
            endpoint.render(&mut playback, chunk).unwrap();
            events.extend(
                endpoint
                    .notes
                    .iter()
                    .map(|(offset, note)| (elapsed + offset, *note)),
            );
            elapsed += chunk.len();
        }
        let [(0, released), (0, restarted), (375, ended)] = events.as_slice() else {
            panic!("block {block}: unexpected events {events:?}")
        };
        assert!(
            released.kind == Off && released.note_id == original.note_id,
            "block {block}"
        );
        assert!(
            restarted.kind == On && restarted.note_id != original.note_id,
            "block {block}"
        );
        assert_eq!(
            (restarted.pitch, restarted.channel, restarted.value),
            (64, 3, 98)
        );
        assert!(
            ended.kind == Off && ended.note_id == restarted.note_id,
            "block {block}"
        );
    }
}

#[test]
fn timed_play_from_releases_and_restarts_a_held_session_note() {
    use crate::TimedTransportCommand;
    use crate::playback::{Playback, PlaybackAction, PlaybackCommand};

    let (revision, clip) = session_held_note_fixture();

    for block in [1, 7, 64, 128, 256, 512] {
        let mut playback = Playback::from_prepared(Arc::clone(&revision));
        playback
            .try_apply_action(PlaybackAction::LaunchAndPlay(
                SessionPlaybackCommand::LaunchClip {
                    clip,
                    quantization: LaunchQuantization::Immediate,
                },
            ))
            .unwrap();
        let mut endpoint = NoteEndpoint::default();
        let mut output = [[0.0; 2]; 512];
        let mut events = Vec::new();
        for (index, part) in output.chunks_mut(block).enumerate() {
            let start = index * block;
            let end = start + part.len();
            let commands = if start <= 16 && 16 < end {
                vec![TimedTransportCommand {
                    offset: 16 - start,
                    command: PlaybackCommand::PlayFrom(12_000),
                }]
            } else {
                Vec::new()
            };
            endpoint.next_offset = 0;
            endpoint.notes.clear();
            playback
                .render_with_timed_transport_and_foreign_processors(part, &commands, &mut endpoint)
                .unwrap();
            assert!(!endpoint.rejected, "block {block}");
            events.extend(
                endpoint
                    .notes
                    .iter()
                    .map(|(offset, note)| (start + offset, *note)),
            );
        }
        let [(0, original), (16, released), (16, restarted), (391, ended)] = events.as_slice()
        else {
            panic!("block {block}: unexpected events {events:?}")
        };
        assert!(original.kind == On && original.pitch == 64 && original.channel == 3);
        assert!(released.kind == Off && released.note_id == original.note_id);
        assert!(restarted.kind == On && restarted.note_id != original.note_id);
        assert_eq!(
            (restarted.pitch, restarted.channel, restarted.value),
            (64, 3, 98)
        );
        assert!(ended.kind == Off && ended.note_id == restarted.note_id);
    }
}

#[test]
fn console_clip_replaces_arrangement_gates_and_stop_releases_its_note() {
    use crate::LaunchQuantization::Immediate;
    let (mut editor, identity) = fixture();
    let track = editor.project().tracks()[0].id();
    let Created::Scene(scene) = editor
        .execute(Command::from(hex_project::ClipCommand::AddScene {
            name: "console".into(),
        }))
        .unwrap()
    else {
        panic!("scene")
    };
    let Created::SessionClip(clip) = editor
        .execute(Command::from(
            hex_project::ClipCommand::CreateSessionMidiClip {
                track,
                scene,
                name: "console notes".into(),
                source_length: BeatTime::from_quarters(1).unwrap(),
            },
        ))
        .unwrap()
    else {
        panic!("clip")
    };
    editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
            clip,
            start: BeatTime::ZERO,
            duration: BeatTime::from_quarters(1).unwrap(),
            pitch: 64,
            channel: 3,
            velocity: 98,
        }))
        .unwrap();
    let mut playback = SessionPlayback::new(prepare(&editor, identity, true).unwrap()).unwrap();
    let mut endpoint = NoteEndpoint::default();
    playback.apply(SessionPlaybackCommand::Play).unwrap();
    endpoint.render(&mut playback, &mut [[0.0; 2]; 2]).unwrap();
    let original = endpoint.notes[0].1;
    assert!(original.kind == On && original.pitch == 60);
    playback
        .apply(SessionPlaybackCommand::LaunchClip {
            clip,
            quantization: Immediate,
        })
        .unwrap();
    endpoint.render(&mut playback, &mut [[0.0; 2]; 2]).unwrap();
    let [(0, release), (0, console)] = endpoint.notes.as_slice() else {
        panic!(
            "expected arrangement release and console onset, got {:?}",
            endpoint.notes
        );
    };
    assert!(release.kind == Off && release.note_id == original.note_id);
    assert!(
        console.kind == On
            && console.pitch == 64
            && console.channel == 3
            && console.note_id != original.note_id
    );
    let console_id = console.note_id;
    playback
        .apply(SessionPlaybackCommand::StopTrack {
            track,
            quantization: Immediate,
        })
        .unwrap();
    endpoint.render(&mut playback, &mut [[0.0; 2]; 2]).unwrap();
    let [(0, release)] = endpoint.notes.as_slice() else {
        panic!("expected console release")
    };
    assert!(release.kind == Off && release.note_id == console_id);
    playback
        .apply(SessionPlaybackCommand::BackToArrangement {
            quantization: Immediate,
        })
        .unwrap();
    endpoint.render(&mut playback, &mut [[0.0; 2]; 2]).unwrap();
    assert!(
        endpoint.notes.is_empty(),
        "old arrangement note must not restart"
    );

    editor
        .execute(Command::from(hex_project::MidiCommand::SetMidiClipGain {
            clip,
            gain: hex_project::ClipGain::new(-6_000).unwrap(),
        }))
        .unwrap();
    let mut playback = SessionPlayback::new(prepare(&editor, identity, true).unwrap()).unwrap();
    assert!(matches!(
        playback.apply(SessionPlaybackCommand::LaunchClip {
            clip,
            quantization: Immediate
        }),
        Err(SessionPlaybackError::MutableInstrumentDiagnostic(
            "console clip volume is unavailable for vst3 instruments"
        ))
    ));
}

#[test]
fn seek_and_stop_release_original_notes_and_a_late_fault_refuses_the_block() {
    let (editor, identity) = fixture();
    let revision = prepare(&editor, identity, true).unwrap();
    let mut playback = SessionPlayback::new(revision).unwrap();
    let mut endpoint = NoteEndpoint::default();
    playback.apply(SessionPlaybackCommand::Play).unwrap();
    endpoint.render(&mut playback, &mut [[0.0; 2]; 2]).unwrap();
    let [(0, initial)] = endpoint.notes.as_slice() else {
        panic!("one onset");
    };
    let initial = *initial;
    assert!(initial.kind == On && initial.channel == 2 && initial.pitch == 60);
    playback.apply(SessionPlaybackCommand::Seek(9)).unwrap();
    endpoint.render(&mut playback, &mut [[0.0; 2]; 2]).unwrap();
    let [(0, release)] = endpoint.notes.as_slice() else {
        panic!("seek releases without chasing");
    };
    assert!(release.kind == Off);
    assert_eq!(
        (release.note_id, release.channel, release.pitch),
        (initial.note_id, 2, 60)
    );
    playback.apply(SessionPlaybackCommand::Seek(0)).unwrap();
    endpoint.render(&mut playback, &mut [[0.0; 2]; 1]).unwrap();
    let restarted = endpoint.notes[0].1;
    assert!(restarted.kind == On && restarted.note_id != initial.note_id);
    playback.apply(SessionPlaybackCommand::Stop).unwrap();
    endpoint.render(&mut playback, &mut [[0.0; 2]; 2]).unwrap();
    assert_eq!(
        endpoint.notes,
        [(
            0,
            hex_lattice::foreign::ForeignNote {
                kind: Off,
                value: 0,
                ..restarted
            }
        )]
    );
    playback.apply(SessionPlaybackCommand::Play).unwrap();
    endpoint.fail_at = Some(1);
    let mut output = [[1.0; 2]; 2];
    assert!(endpoint.render(&mut playback, &mut output).is_err());
    assert!(endpoint.rejected);
    assert_eq!(output, [[0.0; 2]; 2]);
    assert_eq!(playback.performance_frame(), 0);
}

#[test]
fn live_vst3_instrument_bypass_off_and_on_releases_notes_silences_and_resumes() {
    let (mut editor, identity) = fixture_at_rate(44_100, BeatTime::from_ratio(1, 4).unwrap());
    let track = editor.project().tracks()[0].id();
    let clip = editor.project().tracks()[0].midi_clips()[0].id();
    let instrument = editor.project().tracks()[0].instrument().unwrap().id();
    // Add a second note later in the clip (at 1/8 beat) to check suppression
    // while bypassed, and a third note (at 1/2 beat) to check resumption after power-on.
    editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
            clip,
            start: BeatTime::from_ratio(1, 8).unwrap(),
            duration: BeatTime::from_ratio(1, 16).unwrap(),
            pitch: 64,
            channel: 2,
            velocity: 96,
        }))
        .unwrap();
    editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
            clip,
            start: BeatTime::from_ratio(1, 2).unwrap(),
            duration: BeatTime::from_ratio(1, 16).unwrap(),
            pitch: 67,
            channel: 2,
            velocity: 100,
        }))
        .unwrap();

    let mut playing = SessionPlayback::new(prepare(&editor, identity, true).unwrap()).unwrap();
    let mut endpoint = NoteEndpoint {
        instrument_sample: 0.5,
        ..NoteEndpoint::default()
    };
    playing.apply(SessionPlaybackCommand::Play).unwrap();
    let mut block = [[0.0; 2]; 256];
    endpoint.render(&mut playing, &mut block).unwrap();
    let [(0, first_onset)] = endpoint.notes.as_slice() else {
        panic!("expected opening note-on before bypass");
    };
    let first_onset = *first_onset;
    assert_eq!(endpoint.last_bypassed, Some(false));
    assert!(block.iter().any(|frame| *frame != [0.0; 2]));

    // 1. Power off the VST3 instrument while the first note is still held.
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::ToggleDeviceBypass { device: instrument },
        ))
        .unwrap();
    let mut bypassed = SessionPlayback::new(prepare(&editor, identity, true).unwrap()).unwrap();
    bypassed
        .inherit_state(&mut playing)
        .expect("powering off a VST3 instrument during playback must succeed live");
    endpoint.render(&mut bypassed, &mut block).unwrap();
    assert_eq!(endpoint.last_bypassed, Some(true));
    assert_eq!(
        endpoint.notes,
        [(
            0,
            hex_lattice::foreign::ForeignNote {
                kind: Off,
                value: 0,
                ..first_onset
            }
        )],
        "held note must emit exact matching NoteOff at offset 0 on power-off"
    );
    assert!(
        block.iter().all(|frame| *frame == [0.0; 2]),
        "bypassed VST3 instrument must output silence"
    );

    // Advance past the 1/8-beat note while bypassed: no NoteOn may fire and output stays silent.
    let quarter = editor
        .project()
        .tempo_map()
        .beat_to_frame(BeatTime::from_ratio(1, 4).unwrap())
        .unwrap();
    while bypassed.performance_frame() < quarter {
        endpoint.render(&mut bypassed, &mut block).unwrap();
        assert_eq!(endpoint.last_bypassed, Some(true));
        assert!(
            endpoint.notes.is_empty(),
            "no notes may fire while bypassed: {:?}",
            endpoint.notes
        );
        assert!(block.iter().all(|frame| *frame == [0.0; 2]));
    }

    // 2. Power the VST3 instrument back on during playback.
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::ToggleDeviceBypass { device: instrument },
        ))
        .unwrap();
    let mut resumed = SessionPlayback::new(prepare(&editor, identity, true).unwrap()).unwrap();
    resumed
        .inherit_state(&mut bypassed)
        .expect("powering a VST3 instrument back on during playback must succeed live");
    let third_note_end = editor
        .project()
        .tempo_map()
        .beat_to_frame(BeatTime::from_ratio(5, 8).unwrap())
        .unwrap();
    let mut seen_notes = Vec::new();
    while resumed.performance_frame() < third_note_end {
        endpoint.render(&mut resumed, &mut block).unwrap();
        assert_eq!(endpoint.last_bypassed, Some(false));
        seen_notes.extend(endpoint.notes.iter().map(|(_, note)| *note));
    }
    assert!(
        seen_notes
            .iter()
            .any(|note| note.kind == On && note.pitch == 67),
        "upcoming note after power-on must trigger cleanly: {seen_notes:?}"
    );
    assert!(
        seen_notes
            .iter()
            .any(|note| note.kind == Off && note.pitch == 67),
        "resumed note must also release cleanly: {seen_notes:?}"
    );
    assert!(
        !seen_notes
            .iter()
            .any(|note| note.pitch == 60 || note.pitch == 64),
        "earlier notes from before/during bypass must not be re-chased: {seen_notes:?}"
    );

    // 3. Also verify deleting a bypassed VST3 instrument remains eligible for held_removal.
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::ToggleDeviceBypass { device: instrument },
        ))
        .unwrap();
    let mut bypassed_again =
        SessionPlayback::new(prepare(&editor, identity, true).unwrap()).unwrap();
    bypassed_again.inherit_state(&mut resumed).unwrap();
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::RemoveInstrument { track },
        ))
        .unwrap();
    let after_remove = prepare(&editor, identity, true).unwrap();
    let mut removed = SessionPlayback::new(Arc::clone(&after_remove)).unwrap();
    removed.handoff_policy.require_continuous_insert = true;
    assert_eq!(
        removed.try_inherit_state_live_from(&mut bypassed_again),
        Err(SessionPlaybackError::DeviceInsertNeedsConfirmation),
        "deleting a bypassed VST3 instrument must offer a clean cut instead of INCOMPATIBLE_HANDOFF"
    );
    bypassed_again.set_playing_at_device_insert_cut(false);
    let mut confirmed = SessionPlayback::new(after_remove).unwrap();
    confirmed
        .try_inherit_state_at_device_insert_cut(&mut bypassed_again)
        .expect("confirmed cut after bypassing a VST3 instrument must succeed");
    // Because bypassing already released all held notes, no held-gate retirement is needed.
    assert_eq!(bypassed_again.retired_foreign_instruments().next(), None);
}

#[test]
fn live_clip_mute_releases_held_vst3_note_and_allows_immediate_track_mute() {
    let (mut editor, identity) = fixture_at_rate(44_100, BeatTime::from_ratio(1, 2).unwrap());
    let track = editor.project().tracks()[0].id();
    let clip = editor.project().tracks()[0].midi_clips()[0].id();
    let first_note = editor.project().tracks()[0].midi_clips()[0]
        .source()
        .notes()[0]
        .id();
    // Add a second note in the same clip so we verify selective note mute
    // leaves unaffected held notes sustaining, followed by full clip mute.
    editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
            clip,
            start: BeatTime::ZERO,
            duration: BeatTime::from_ratio(1, 16).unwrap(),
            pitch: 64,
            channel: 2,
            velocity: 90,
        }))
        .unwrap();
    let mut playing = SessionPlayback::new(prepare(&editor, identity, true).unwrap()).unwrap();
    let mut endpoint = NoteEndpoint::default();
    playing.apply(SessionPlaybackCommand::Play).unwrap();
    let mut block = [[0.0; 2]; 256];
    endpoint.render(&mut playing, &mut block).unwrap();
    assert_eq!(endpoint.notes.len(), 2, "both held notes started");
    let first_onset = endpoint
        .notes
        .iter()
        .find(|(_, note)| note.pitch == 60)
        .expect("pitch 60 onset")
        .1;
    let second_onset = endpoint
        .notes
        .iter()
        .find(|(_, note)| note.pitch == 64)
        .expect("pitch 64 onset")
        .1;

    // 1. Mute only the first note while both notes are held on the VST3 instrument.
    editor
        .execute(Command::from(
            hex_project::MidiCommand::SetMidiNotesActive {
                clip,
                notes: vec![first_note],
                active: false,
            },
        ))
        .unwrap();
    let mut note_muted = SessionPlayback::new(prepare(&editor, identity, true).unwrap()).unwrap();
    note_muted
        .inherit_state(&mut playing)
        .expect("live note mute must reconcile held VST3 gates instead of refusing");
    endpoint.render(&mut note_muted, &mut block).unwrap();
    assert_eq!(
        endpoint.notes,
        [(
            0,
            hex_lattice::foreign::ForeignNote {
                kind: Off,
                value: 0,
                ..first_onset
            }
        )],
        "only the muted note must release at offset 0 while the second note sustains"
    );

    // 2. Mute the entire clip while the second note is still held.
    editor
        .execute(Command::from(hex_project::ClipCommand::SetClipActive {
            clip,
            active: false,
        }))
        .unwrap();
    let mut clip_muted = SessionPlayback::new(prepare(&editor, identity, true).unwrap()).unwrap();
    clip_muted
        .inherit_state(&mut note_muted)
        .expect("live clip mute must reconcile held VST3 gates instead of refusing");
    endpoint.render(&mut clip_muted, &mut block).unwrap();
    assert_eq!(
        endpoint.notes,
        [(
            0,
            hex_lattice::foreign::ForeignNote {
                kind: Off,
                value: 0,
                ..second_onset
            }
        )],
        "muted clip's remaining held note must release at offset 0 with its exact original note_id"
    );

    // 3. Subsequent live track mute and unmute must install immediately without blocking.
    for _ in 0..2 {
        editor
            .execute(Command::from(hex_project::TrackCommand::ToggleMute(track)))
            .unwrap();
        let mut next = SessionPlayback::new(prepare(&editor, identity, true).unwrap()).unwrap();
        next.inherit_state(&mut clip_muted)
            .expect("track mute/unmute after live clip mute must install immediately");
        endpoint.render(&mut next, &mut block).unwrap();
        assert!(endpoint.notes.is_empty());
        clip_muted = next;
    }
}

#[test]
fn live_held_clip_trim_updates_vst3_deadline_without_retriggering() {
    let (mut editor, identity) = fixture_at_rate(44_100, BeatTime::from_ratio(1, 4).unwrap());
    let clip = editor.project().tracks()[0].midi_clips()[0].id();
    let mut playing = SessionPlayback::new(prepare(&editor, identity, true).unwrap()).unwrap();
    let mut endpoint = NoteEndpoint::default();
    playing.apply(SessionPlaybackCommand::Play).unwrap();
    let mut block = [[0.0; 2]; 256];
    endpoint.render(&mut playing, &mut block).unwrap();
    let [(0, onset)] = endpoint.notes.as_slice() else {
        panic!("one held onset before trim");
    };
    let onset = *onset;

    // Trim the clip's right edge so the still-held note ends at 1/16 beat instead of 1/4 beat.
    let shorter = BeatTime::from_ratio(1, 16).unwrap();
    let expected_gate = editor.project().tempo_map().beat_to_frame(shorter).unwrap();
    editor
        .execute(Command::from(hex_project::MidiCommand::TrimMidiClipEdge {
            clip,
            edge: hex_project::TrimEdge::Right,
            beat: shorter,
        }))
        .unwrap();
    let mut edited = SessionPlayback::new(prepare(&editor, identity, true).unwrap()).unwrap();
    edited
        .inherit_state(&mut playing)
        .expect("trimming a clip over a held note must update its deadline live");

    let mut events = Vec::new();
    let blocks_until_release =
        (expected_gate - edited.performance_frame()) / block.len() as u64 + 1;
    for _ in 0..blocks_until_release {
        let start = edited.performance_frame();
        endpoint.render(&mut edited, &mut block).unwrap();
        events.extend(
            endpoint
                .notes
                .iter()
                .map(|(offset, note)| (start + *offset as u64, *note)),
        );
    }
    assert_eq!(
        events,
        [(
            expected_gate,
            hex_lattice::foreign::ForeignNote {
                kind: Off,
                value: 0,
                ..onset
            }
        )]
    );
}

#[test]
fn range_deactivation_releases_held_vst3_gate_and_allows_mute_and_unmute() {
    let (mut editor, identity) = fixture_at_rate(44_100, BeatTime::from_ratio(1, 32).unwrap());
    let track = editor.project().tracks()[0].id();
    let mut playing = SessionPlayback::new(prepare(&editor, identity, true).unwrap()).unwrap();
    let mut endpoint = NoteEndpoint::default();
    playing.apply(SessionPlaybackCommand::Play).unwrap();
    let mut block = [[0.0; 2]; 256];
    endpoint.render(&mut playing, &mut block).unwrap();
    let [(0, onset)] = endpoint.notes.as_slice() else {
        panic!("one hosted onset before the edit");
    };
    let onset = *onset;
    let frames_at = |beat| editor.project().tempo_map().beat_to_frame(beat).unwrap();
    let end = frames_at(BeatTime::from_ratio(1, 1).unwrap());
    let range = hex_project::TimeRange::new(vec![track], 0, end).unwrap();
    editor
        .execute(Command::from(
            hex_project::ClipCommand::SetTimeRangeActive {
                range,
                active: false,
            },
        ))
        .unwrap();
    let mut edited = SessionPlayback::new(prepare(&editor, identity, true).unwrap()).unwrap();
    edited
        .inherit_state(&mut playing)
        .expect("live range deactivation must reconcile held VST3 gates");
    assert_eq!(edited.performance_frame(), 256);
    endpoint.render(&mut edited, &mut block).unwrap();
    assert_eq!(
        endpoint.notes,
        [(
            0,
            hex_lattice::foreign::ForeignNote {
                kind: Off,
                value: 0,
                ..onset
            }
        )]
    );
    for _ in 0..2 {
        editor
            .execute(Command::from(hex_project::TrackCommand::ToggleMute(track)))
            .unwrap();
        let mut next = SessionPlayback::new(prepare(&editor, identity, true).unwrap()).unwrap();
        next.inherit_state(&mut edited).unwrap();
        endpoint.render(&mut next, &mut block).unwrap();
        assert!(endpoint.notes.is_empty());
        edited = next;
    }
}

#[test]
fn compatible_gain_edit_keeps_the_accepted_instrument_note_until_release() {
    let (mut editor, identity) = fixture_with_duration(BeatTime::from_ratio(1, 128).unwrap());
    let original = prepare(&editor, identity, true).unwrap();
    let prepared_track = &original.arrangement().tracks()[0];
    let track = prepared_track.canonical_track_id().unwrap();
    let mut deadline = None;
    prepared_track
        .for_each_mutable_midi_span(0, 1, |span| deadline = Some(span.gate_end))
        .unwrap();
    let mut playing = SessionPlayback::new(original).unwrap();
    let mut endpoint = NoteEndpoint::default();
    playing.apply(SessionPlaybackCommand::Play).unwrap();
    endpoint.render(&mut playing, &mut [[0.0; 2]; 2]).unwrap();
    let [(0, onset)] = endpoint.notes.as_slice() else {
        panic!("one onset");
    };
    let onset = *onset;

    editor
        .execute(Command::from(hex_project::TrackCommand::Gain {
            track,
            gain: 0.5,
        }))
        .unwrap();
    let mut edited = SessionPlayback::new(prepare(&editor, identity, true).unwrap()).unwrap();
    edited.inherit_state(&mut playing).unwrap();
    assert_eq!(edited.performance_frame(), 2);
    endpoint.render(&mut edited, &mut [[0.0; 2]; 2]).unwrap();
    assert!(endpoint.notes.is_empty());

    let frames_until_release = usize::try_from(deadline.unwrap() - 4).unwrap();
    endpoint
        .render(&mut edited, &mut vec![[0.0; 2]; frames_until_release + 1])
        .unwrap();
    assert_eq!(
        endpoint.notes,
        [(
            frames_until_release,
            hex_lattice::foreign::ForeignNote {
                kind: Off,
                value: 0,
                ..onset
            }
        )]
    );
}

#[test]
fn running_tempo_edit_keeps_the_foreign_gate_and_moves_its_deadline() {
    for (looped, tempo, donor_cut, arrangement_cut, gate_end) in [
        (false, 90_000_000, 256, 341, 1000),
        (true, 90_000_000, 256, 341, 1000),
        // The attack rounds to the candidate cut and must not retrigger.
        (false, 1_000_000_000, 1, 0, 90),
        // The authored release belongs to the candidate's first sample.
        (false, 90_000_000, 750, 1000, 1000),
    ] {
        let (mut editor, identity) = fixture_with_duration(BeatTime::from_ratio(1, 32).unwrap());
        if looped {
            editor
                .execute(Command::from(hex_project::TrackCommand::SetLoopRegion {
                    start: 0,
                    end: 1024,
                    enabled: true,
                }))
                .unwrap();
        }
        let original = prepare(&editor, identity, true).unwrap();
        let latency = original.arrangement().main_latency_frames() as usize;
        assert!(latency > 0);
        let mut playing = SessionPlayback::new(original).unwrap();
        let mut endpoint = NoteEndpoint {
            instrument_sample: 0.25,
            ..Default::default()
        };
        playing.apply(SessionPlaybackCommand::Play).unwrap();
        if looped {
            endpoint
                .render(&mut playing, &mut [[0.0; 2]; 1024])
                .unwrap();
        }
        endpoint
            .render(&mut playing, &mut vec![[0.0; 2]; donor_cut])
            .unwrap();
        let [(0, onset)] = endpoint.notes.as_slice() else {
            panic!("one held note at the start of this pass");
        };
        assert!(onset.kind == On);
        let onset = *onset;
        let cut = playing.performance_frame();

        editor
            .execute(Command::from(hex_project::TrackCommand::SetProjectTempo {
                tempo: hex_project::Tempo::new(tempo).unwrap(),
            }))
            .unwrap();
        let mut changed_worker =
            SessionPlayback::new(prepare_epoch(&editor, identity, true, 2).unwrap()).unwrap();
        assert!(matches!(
            changed_worker.try_inherit_state_live_from(&mut playing),
            Err(super::super::foreign_arrangement::INCOMPATIBLE_HANDOFF)
        ));
        let mut edited = SessionPlayback::new(prepare(&editor, identity, true).unwrap()).unwrap();
        let report = edited.try_inherit_state_live_from(&mut playing).unwrap();
        assert!(!report.running_audio_restart());
        assert_eq!(edited.performance_frame(), cut);
        assert_eq!(edited.arrangement_frame(), arrangement_cut as u64);
        assert_eq!(edited.arrangement_loop_state().pass, u64::from(looped));

        let release = gate_end - arrangement_cut;
        let mut output = vec![[0.0; 2]; release + 1];
        endpoint.render(&mut edited, &mut output).unwrap();
        let silence = latency.saturating_sub(donor_cut);
        assert!(output[..silence].iter().all(|frame| *frame == [0.0; 2]));
        assert!(output[silence..].iter().all(|frame| *frame == [0.25; 2]));
        assert_eq!(
            endpoint.notes,
            [(
                release,
                hex_lattice::foreign::ForeignNote {
                    kind: Off,
                    value: 0,
                    ..onset
                }
            )]
        );
    }
}

#[test]
fn confirmed_main_limiter_keeps_the_foreign_gate_on_the_original_worker() {
    let (mut editor, identity) = fixture_with_duration(BeatTime::from_ratio(1, 32).unwrap());
    let original = prepare(&editor, identity, true).unwrap();
    let mut deadline = None;
    original.arrangement().tracks()[0]
        .for_each_mutable_midi_span(0, 1, |span| deadline = Some(span.gate_end))
        .unwrap();
    let mut playing = SessionPlayback::new(original).unwrap();
    let mut endpoint = NoteEndpoint::default();
    playing.apply(SessionPlaybackCommand::Play).unwrap();
    endpoint.render(&mut playing, &mut [[0.0; 2]; 256]).unwrap();
    let [(0, onset)] = endpoint.notes.as_slice() else {
        panic!("one original note-on");
    };
    assert!(onset.kind == On);
    let onset = *onset;

    editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertMainDevice {
                before: None,
                state: hex_devices::limiter::LimiterDefinition
                    .default_state()
                    .unwrap(),
            },
        ))
        .unwrap();
    playing.set_playing_at_device_insert_cut(false);
    let mut replacement =
        SessionPlayback::new(prepare_epoch(&editor, identity, true, 2).unwrap()).unwrap();
    assert!(matches!(
        replacement.try_inherit_state_at_device_insert_cut(&mut playing),
        Err(super::super::foreign_arrangement::INCOMPATIBLE_HANDOFF)
    ));

    let mut edited = SessionPlayback::new(prepare(&editor, identity, true).unwrap()).unwrap();
    edited
        .try_inherit_state_at_device_insert_cut(&mut playing)
        .unwrap();
    assert_eq!(edited.performance_frame(), 256);
    assert_eq!(edited.arrangement_frame(), 256);
    edited.set_playing_at_device_insert_cut(true);
    let release = usize::try_from(deadline.unwrap() - 256).unwrap();
    endpoint
        .render(&mut edited, &mut vec![[0.0; 2]; release + 1])
        .unwrap();
    assert_eq!(
        endpoint.notes,
        [(
            release,
            hex_lattice::foreign::ForeignNote {
                kind: Off,
                value: 0,
                ..onset
            }
        )]
    );
}

#[test]
fn confirmed_hosted_main_append_keeps_the_original_instrument_gate() {
    let (mut editor, instrument) = fixture_with_duration(BeatTime::from_ratio(1, 32).unwrap());
    let original = prepare(&editor, instrument, true).unwrap();
    let mut deadline = None;
    original.arrangement().tracks()[0]
        .for_each_mutable_midi_span(0, 1, |span| deadline = Some(span.gate_end))
        .unwrap();
    let mut playing = SessionPlayback::new(original).unwrap();
    let mut endpoint = NoteEndpoint::default();
    playing.apply(SessionPlaybackCommand::Play).unwrap();
    endpoint.render(&mut playing, &mut [[0.0; 2]; 256]).unwrap();
    let [(0, onset)] = endpoint.notes.as_slice() else {
        panic!("one original note-on");
    };
    assert!(onset.kind == On);
    let onset = *onset;

    let Created::Device(device) = editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertMainDevice {
                before: None,
                state: state(19).unwrap(),
            },
        ))
        .unwrap()
    else {
        panic!("one hosted Main effect");
    };
    let owner = ProcessorChainOwner::Main;
    let prepared = prepare_hosted_insert(&editor, instrument, owner, device);
    let mut edited = SessionPlayback::new(prepared).unwrap();

    playing.set_playing_at_device_insert_cut(false);
    edited
        .try_inherit_state_at_device_insert_cut(&mut playing)
        .unwrap();
    assert_eq!(edited.performance_frame(), 256);
    assert_eq!(edited.arrangement_frame(), 256);
    edited.set_playing_at_device_insert_cut(true);
    endpoint.effect = Some(Borrowed::new(owner, device.value()));
    let release = usize::try_from(deadline.unwrap() - 256).unwrap();
    endpoint
        .render(&mut edited, &mut vec![[0.0; 2]; release + 1])
        .unwrap();
    assert_eq!(
        endpoint.notes,
        [(
            release,
            hex_lattice::foreign::ForeignNote {
                kind: Off,
                value: 0,
                ..onset
            }
        )]
    );
}

#[test]
fn adding_delay_during_a_loop_keeps_the_foreign_instrument_gate_and_clock() {
    let (mut editor, identity) = fixture_with_duration(BeatTime::from_ratio(1, 128).unwrap());
    let track = editor.project().tracks()[0].id();
    editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "independent track".into(),
        }))
        .unwrap();
    editor
        .execute(Command::from(hex_project::TrackCommand::SetLoopRegion {
            start: 0,
            end: 1024,
            enabled: true,
        }))
        .unwrap();
    let original = prepare(&editor, identity, true).unwrap();
    let mut deadline = None;
    original.arrangement().tracks()[0]
        .for_each_mutable_midi_span(0, 1, |span| deadline = Some(span.gate_end))
        .unwrap();
    let mut playing = SessionPlayback::new(original).unwrap();
    let mut endpoint = NoteEndpoint::default();
    playing.apply(SessionPlaybackCommand::Play).unwrap();
    endpoint
        .render(&mut playing, &mut [[0.0; 2]; 1024])
        .unwrap();
    endpoint.render(&mut playing, &mut [[0.0; 2]; 32]).unwrap();
    let [(0, onset)] = endpoint.notes.as_slice() else {
        panic!("one onset after the wrap");
    };
    assert!(onset.kind == On);
    let onset = *onset;

    editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: hex_devices::delay::DelayDefinition.default_state().unwrap(),
        }))
        .unwrap();
    let mut edited = SessionPlayback::new(prepare(&editor, identity, true).unwrap()).unwrap();
    edited.try_inherit_state_live_from(&mut playing).unwrap();
    assert_eq!(edited.performance_frame(), 1056);
    assert_eq!(edited.arrangement_frame(), 32);
    assert!(edited.playing());
    endpoint.render(&mut edited, &mut [[0.0; 2]; 8]).unwrap();
    assert!(endpoint.notes.is_empty());

    editor
        .execute(Command::from(hex_project::TrackCommand::Gain {
            track,
            gain: 0.5,
        }))
        .unwrap();
    let mut adjusted = SessionPlayback::new(prepare(&editor, identity, true).unwrap()).unwrap();
    adjusted.try_inherit_state_live_from(&mut edited).unwrap();
    let release = usize::try_from(deadline.unwrap() - 40).unwrap();
    endpoint
        .render(&mut adjusted, &mut vec![[0.0; 2]; release + 1])
        .unwrap();
    assert_eq!(
        endpoint.notes,
        [(
            release,
            hex_lattice::foreign::ForeignNote {
                kind: Off,
                value: 0,
                ..onset
            }
        )]
    );
}

#[test]
fn moving_a_wrapped_loop_keeps_foreign_gates_through_live_effect_edits() {
    for on_main in [false, true] {
        let short_note = BeatTime::from_ratio(1, 128).unwrap();
        let (mut editor, instrument) = fixture_with_duration(short_note);
        let track = editor.project().tracks()[0].id();
        let clip = editor.project().tracks()[0].midi_clips()[0].id();
        editor
            .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
                clip,
                start: BeatTime::from_ratio(1, 32).unwrap(),
                duration: short_note,
                pitch: 67,
                channel: 2,
                velocity: 101,
            }))
            .unwrap();
        editor
            .execute(Command::from(hex_project::TrackCommand::SetLoopRegion {
                start: 512,
                end: 1024,
                enabled: true,
            }))
            .unwrap();
        let revision = prepare(&editor, instrument, true).unwrap();
        let instrument_latency = revision.arrangement().main_latency_frames() as usize;
        let (mut onset_frame, mut release_frame) = (0, 0);
        revision.arrangement().tracks()[0]
            .for_each_mutable_midi_span(512, 1024, |span| {
                onset_frame = span.start;
                release_frame = span.gate_end;
            })
            .unwrap();
        assert!((512..1024).contains(&onset_frame));
        let mut playing = SessionPlayback::new(revision).unwrap();
        let mut endpoint = NoteEndpoint {
            instrument_sample: 0.5,
            ..Default::default()
        };
        playing.apply(SessionPlaybackCommand::Play).unwrap();
        endpoint
            .render(&mut playing, &mut [[0.0; 2]; 1024])
            .unwrap();
        let mut dry = vec![[0.0; 2]; (onset_frame - 512 + 8) as usize];
        endpoint.render(&mut playing, &mut dry).unwrap();
        let [(_, onset)] = endpoint.notes.as_slice() else {
            panic!("one onset on the wrapped pass");
        };
        let onset = *onset;
        assert_eq!((onset.kind, onset.pitch), (On, 67));
        let cut = playing.arrangement_frame();
        let performance = playing.performance_frame();
        assert_eq!(cut, onset_frame + 8);
        assert_eq!(performance - cut, 512);

        editor
            .execute(Command::from(hex_project::TrackCommand::SetLoopRegion {
                start: 0,
                end: 512,
                enabled: true,
            }))
            .unwrap();
        let mut moved = SessionPlayback::new(prepare(&editor, instrument, true).unwrap()).unwrap();
        moved.try_inherit_state_live_from(&mut playing).unwrap();
        assert_eq!(
            (moved.arrangement_frame(), moved.performance_frame()),
            (cut, performance)
        );
        endpoint.render(&mut moved, &mut [[0.0; 2]; 8]).unwrap();
        assert_eq!(moved.arrangement_frame(), cut + 8);
        assert!(endpoint.notes.is_empty());

        let state = state(19).unwrap();
        let (owner, command) = if on_main {
            (
                ProcessorChainOwner::Main,
                Command::from(hex_project::DeviceCommand::InsertMainDevice {
                    before: None,
                    state,
                }),
            )
        } else {
            (
                ProcessorChainOwner::Track(track.value()),
                Command::from(hex_project::DeviceCommand::InsertDevice {
                    track,
                    before: None,
                    state,
                }),
            )
        };
        let Created::Device(device) = editor.execute(command).unwrap() else {
            panic!("one hosted effect");
        };
        let effect = BorrowedDefinition {
            binding_epoch: Some(1),
            unbounded_tail: false,
            instances: vec![(
                ProcessorInstanceIdentity::new(owner, device.value()).unwrap(),
                3,
            )],
        };
        let synth = InstrumentDefinition {
            identity: instrument,
            second: None,
            paired_move_timing: false,
            instrument_profile: true,
            epoch: 1,
        };
        let definitions: [&dyn NativeDeviceDefinition; 2] = [&synth, &effect];
        let registry = NativeDeviceRegistry::new(&definitions).unwrap();
        let prepare_effect_edit = |editor: &Editor| {
            let candidate = PreparedRevision::prepare_with_effect_registry(
                editor.project(),
                &std::collections::BTreeMap::new(),
                Arc::new(SineTable::new()),
                None,
                &registry,
            )
            .unwrap();
            SessionPlayback::new(Arc::new(candidate)).unwrap()
        };
        let mut inserted = prepare_effect_edit(&editor);
        inserted.try_inherit_state_live_from(&mut moved).unwrap();
        assert_eq!(
            (inserted.arrangement_frame(), inserted.performance_frame()),
            (cut + 8, performance + 8)
        );
        let mut effect = Borrowed::new(owner, device.value());
        // Track insertion starts a fresh compensation epoch. Main can use
        // the instrument origins already retained in the old delay bank.
        if !on_main {
            effect.initial_unstamped_frames = instrument_latency;
        }
        endpoint.effect = Some(effect);
        let mut wet = [[0.0; 2]; 64];
        endpoint.render(&mut inserted, &mut wet).unwrap();
        let dry_sample = *dry.last().unwrap();
        assert_eq!(wet[63], dry_sample.map(|sample| sample * 0.25));
        assert_ne!(wet[63], [0.0; 2]);
        assert!(endpoint.notes.is_empty());

        if !on_main {
            editor
                .execute(Command::from(hex_project::DeviceCommand::RemoveDevice(
                    device,
                )))
                .unwrap();
            let mut without_active_effect = prepare_effect_edit(&editor);
            assert!(matches!(
                without_active_effect.try_inherit_state_live_from(&mut inserted),
                Err(super::super::foreign_arrangement::INCOMPATIBLE_HANDOFF)
            ));
            assert!(editor.undo());
        }
        editor
            .execute(Command::from(
                hex_project::DeviceCommand::ToggleDeviceBypass { device },
            ))
            .unwrap();
        let mut bypassed = prepare_effect_edit(&editor);
        bypassed.try_inherit_state_live_from(&mut inserted).unwrap();
        let mut aligned_dry = [[0.0; 2]; 64];
        endpoint.render(&mut bypassed, &mut aligned_dry).unwrap();
        assert_eq!(aligned_dry[63], dry_sample);
        assert!(endpoint.notes.is_empty());
        assert_eq!(endpoint.effect.as_ref().unwrap().processed, 128);

        let mut playing = if on_main {
            bypassed
        } else {
            editor
                .execute(Command::from(hex_project::DeviceCommand::RemoveDevice(
                    device,
                )))
                .unwrap();
            let mut removed = prepare_effect_edit(&editor);
            removed.try_inherit_state_live_from(&mut bypassed).unwrap();
            assert_eq!(removed.performance_frame(), bypassed.performance_frame());
            assert_eq!(removed.arrangement_frame(), bypassed.arrangement_frame());
            endpoint.effect = None;
            removed
        };
        let release = (release_frame - playing.arrangement_frame()) as usize;
        let mut after = vec![[0.0; 2]; release + 1];
        endpoint.render(&mut playing, &mut after).unwrap();
        assert_eq!(after.last().unwrap(), &dry_sample);
        assert_eq!(
            endpoint.notes,
            [(
                release,
                hex_lattice::foreign::ForeignNote {
                    kind: Off,
                    value: 0,
                    ..onset
                }
            )]
        );
    }
}

#[test]
fn incompatible_edits_wait_for_the_original_note_off() {
    let (mut editor, identity) = fixture();
    let original = prepare(&editor, identity, true).unwrap();
    let prepared_track = &original.arrangement().tracks()[0];
    let track = prepared_track.canonical_track_id().unwrap();
    let mut note = None;
    prepared_track
        .for_each_mutable_midi_span(0, 1, |span| note = Some(span.note))
        .unwrap();
    let mut replacement =
        SessionPlayback::new(prepare_epoch(&editor, identity, true, 2).unwrap()).unwrap();
    let mut playing = SessionPlayback::new(original).unwrap();
    let mut endpoint = NoteEndpoint::default();
    playing.apply(SessionPlaybackCommand::Play).unwrap();
    endpoint.render(&mut playing, &mut [[0.0; 2]; 2]).unwrap();
    let onset = endpoint.notes[0].1;
    assert!(matches!(
        replacement.inherit_state(&mut playing),
        Err(super::super::foreign_arrangement::INCOMPATIBLE_HANDOFF)
    ));

    // Deleting a held MIDI note reconciles live instead of rejecting, emitting
    // NoteOff at offset 0 on the retained worker. Verify on a fresh playing graph
    // so `playing` still holds the original note for the instrument-removal check.
    let mut for_note_delete =
        SessionPlayback::new(prepare(&editor, identity, true).unwrap()).unwrap();
    for_note_delete.apply(SessionPlaybackCommand::Play).unwrap();
    endpoint
        .render(&mut for_note_delete, &mut [[0.0; 2]; 2])
        .unwrap();
    let delete_onset = endpoint.notes[0].1;
    editor
        .execute(Command::from(hex_project::MidiCommand::RemoveMidiNote(
            note.unwrap(),
        )))
        .unwrap();
    let mut removed_note = SessionPlayback::new(prepare(&editor, identity, true).unwrap()).unwrap();
    removed_note
        .inherit_state(&mut for_note_delete)
        .expect("removing a held MIDI note must reconcile live");
    endpoint
        .render(&mut removed_note, &mut [[0.0; 2]; 2])
        .unwrap();
    assert_eq!(
        endpoint.notes,
        [(
            0,
            hex_lattice::foreign::ForeignNote {
                kind: Off,
                value: 0,
                ..delete_onset
            }
        )]
    );
    assert!(editor.undo());

    editor
        .execute(Command::from(
            hex_project::DeviceCommand::RemoveInstrument { track },
        ))
        .unwrap();
    let mut removed = SessionPlayback::new(prepare(&editor, identity, true).unwrap()).unwrap();
    assert!(removed.inherit_state(&mut playing).is_err());
    assert_eq!(playing.performance_frame(), 2);
    playing.apply(SessionPlaybackCommand::Stop).unwrap();
    assert!(removed.inherit_state(&mut playing).is_err());
    endpoint.render(&mut playing, &mut [[0.0; 2]; 2]).unwrap();
    assert_eq!(endpoint.notes.len(), 1);
    assert!(endpoint.notes[0].1.kind == Off);
    assert_eq!(endpoint.notes[0].1.note_id, onset.note_id);
    removed.inherit_state(&mut playing).unwrap();
}

#[test]
fn loop_and_transport_release_notes_with_the_identity_of_the_current_pass() {
    for partition in [1, 7, 64, 128, 256, 512] {
        for stop in [false, true] {
            let (mut editor, identity) = fixture();
            editor
                .execute(Command::from(hex_project::TrackCommand::SetLoopRegion {
                    start: 0,
                    end: 11,
                    enabled: true,
                }))
                .unwrap();
            let revision = prepare(&editor, identity, true).unwrap();
            let mut playback = SessionPlayback::new(revision).unwrap();
            let mut endpoint = NoteEndpoint::default();
            playback.apply(SessionPlaybackCommand::Play).unwrap();
            let mut frames = [[0.0; 2]; 1025];
            let mut events = Vec::new();
            let mut origin = 0;
            for chunk in frames.chunks_mut(partition) {
                endpoint.render(&mut playback, chunk).unwrap();
                events.extend(
                    endpoint
                        .notes
                        .iter()
                        .map(|(offset, note)| (origin + offset, *note)),
                );
                origin += chunk.len();
            }
            let (frame, first) = events.first().copied().expect("initial onset");
            assert_eq!(frame, 0);
            assert!(
                first.kind == On && first.pitch == 60 && first.channel == 2 && first.value == 101
            );
            let wraps = (frames.len() - 1) / 11;
            assert_eq!(
                events.len(),
                1 + 2 * wraps,
                "partition={partition} stop={stop}"
            );
            let mut current = first;
            let mut ids = std::collections::HashSet::from([first.note_id]);
            for wrap in 1..=wraps {
                let (off_frame, off) = events[2 * wrap - 1];
                let (on_frame, on) = events[2 * wrap];
                assert_eq!((off_frame, on_frame), (11 * wrap, 11 * wrap));
                assert!(
                    off.kind == Off
                        && off.note_id == current.note_id
                        && off.pitch == 60
                        && off.channel == 2
                );
                assert!(on.kind == On && on.pitch == 60 && on.channel == 2 && on.value == 101);
                assert!(ids.insert(on.note_id), "reused note ID at wrap {wrap}");
                current = on;
            }
            playback
                .apply(if stop {
                    SessionPlaybackCommand::Stop
                } else {
                    SessionPlaybackCommand::Pause
                })
                .unwrap();
            endpoint.render(&mut playback, &mut [[0.0; 2]; 1]).unwrap();
            assert_eq!(
                endpoint.notes,
                [(
                    0,
                    hex_lattice::foreign::ForeignNote {
                        kind: Off,
                        value: 0,
                        ..current
                    }
                )],
                "partition={partition} stop={stop}"
            );
        }
    }
}

#[test]
fn timed_transport_preserves_foreign_note_offsets_and_rejects_the_staged_callback() {
    use crate::playback::{Playback, PlaybackCommand};
    use crate::{TimedTransportCommand as Timed, TimedTransportError};
    let (editor, identity) = fixture();
    let revision = prepare(&editor, identity, true).unwrap();
    let commands = [
        Timed {
            offset: 0,
            command: PlaybackCommand::PlayFrom(0),
        },
        Timed {
            offset: 5,
            command: PlaybackCommand::Pause,
        },
        Timed {
            offset: 5,
            command: PlaybackCommand::PlayFrom(0),
        },
        Timed {
            offset: 10,
            command: PlaybackCommand::Pause,
        },
    ];
    let mut playback = Playback::from_prepared(Arc::clone(&revision));
    let mut endpoint = NoteEndpoint {
        instrument_sample: 0.25,
        ..Default::default()
    };
    let mut output = [[0.0; 2]; 16];
    playback
        .render_with_timed_transport_and_foreign_processors(&mut output, &commands, &mut endpoint)
        .unwrap();
    assert!(!endpoint.rejected);
    let events = &endpoint.notes;
    assert_eq!(events.len(), 4, "{events:?}");
    assert_eq!((events[0].0, events[0].1.kind), (0, On));
    assert_eq!((events[1].0, events[1].1.kind), (5, Off));
    assert_eq!((events[2].0, events[2].1.kind), (5, On));
    assert_eq!((events[3].0, events[3].1.kind), (10, Off));
    assert_eq!(events[0].1.note_id, events[1].1.note_id);
    assert_eq!(events[2].1.note_id, events[3].1.note_id);
    assert_ne!(events[0].1.note_id, events[2].1.note_id);

    let mut invalid = Playback::from_prepared(Arc::clone(&revision));
    let mut endpoint = NoteEndpoint::default();
    let mut untouched = [[9.0; 2]; 16];
    assert_eq!(
        invalid.render_with_timed_transport_and_foreign_processors(
            &mut untouched,
            &[Timed {
                offset: 17,
                command: PlaybackCommand::Play
            }],
            &mut endpoint
        ),
        Err(TimedTransportError::InvalidOffset { index: 0 })
    );
    assert_eq!(untouched, [[9.0; 2]; 16]);
    assert!(!endpoint.rejected && endpoint.notes.is_empty());
    assert!(!invalid.playing());

    let mut failing = Playback::from_prepared(Arc::clone(&revision));
    let mut endpoint = NoteEndpoint {
        fail_at: Some(6),
        ..Default::default()
    };
    let mut output = [[9.0; 2]; 16];
    assert!(matches!(
        failing.render_with_timed_transport_and_foreign_processors(
            &mut output,
            &commands,
            &mut endpoint
        ),
        Err(TimedTransportError::Render { offset: 5, .. })
    ));
    assert!(endpoint.rejected);
    assert_eq!(output, [[0.0; 2]; 16]);

    let mut failing = Playback::from_prepared(revision);
    let mut endpoint = NoteEndpoint::default();
    let mut output = [[9.0; 2]; 16];
    let commands = [
        commands[0],
        Timed {
            offset: 5,
            command: PlaybackCommand::PlayFrom(u64::MAX),
        },
    ];
    assert!(matches!(
        failing.render_with_timed_transport_and_foreign_processors(
            &mut output,
            &commands,
            &mut endpoint
        ),
        Err(TimedTransportError::Action { index: 1, .. })
    ));
    assert!(endpoint.rejected);
    assert_eq!(output, [[0.0; 2]; 16]);
}

#[test]
fn timed_mixed_pages_and_foreign_instrument_keep_offsets_and_refusal() {
    use crate::compile::PreparedAudioSource;
    use crate::native_device_resources::{PreparedDeviceResources, ResidentDeviceAssets};
    use crate::playback::{Playback, PlaybackCommand};
    use crate::{
        BorrowedMediaPage, MediaPages, STREAM_PAGE_FRAMES, StreamSourceKey, StreamedSourceMetadata,
        TimedTransportCommand as Timed, TimedTransportError,
    };
    use std::sync::atomic::AtomicBool;

    struct Pages {
        key: StreamSourceKey,
        data: Vec<Frame>,
        missing: bool,
        requests: Vec<(StreamSourceKey, u64)>,
    }
    impl MediaPages for Pages {
        fn page(&mut self, key: StreamSourceKey, index: u64) -> Option<BorrowedMediaPage<'_>> {
            if self.missing || key != self.key {
                return None;
            }
            let start = usize::try_from(index)
                .ok()?
                .checked_mul(STREAM_PAGE_FRAMES)?;
            let end = start.checked_add(STREAM_PAGE_FRAMES)?.min(self.data.len());
            (start < end).then_some(BorrowedMediaPage {
                page_index: index,
                frames: &self.data[start..end],
            })
        }
        fn request_page(&mut self, key: StreamSourceKey, index: u64) {
            self.requests.push((key, index));
        }
    }
    let (mut editor, identity) = fixture();
    let Created::Imported { asset, track, .. } = editor
        .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
            name: "stream".into(),
            path: "stream.wav".into(),
            sample_rate: 48_000,
            frames: 8192,
        }))
        .unwrap()
    else {
        panic!("stream")
    };
    editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: crate::default_native_device_state(
                hex_lattice_contract::DeviceTypeId::from_static("hex.utility"),
            )
            .unwrap(),
        }))
        .unwrap();
    let key = StreamSourceKey::new(23, asset);
    let source =
        StreamedSourceMetadata::new(key, 48_000, 48_000, 8192, 8192, 0, [0x48; 32]).unwrap();
    let media = std::collections::BTreeMap::from([(
        asset,
        PreparedAudioSource::Streamed(Arc::new(source)),
    )]);
    let cancelled = AtomicBool::new(false);
    let resources = PreparedDeviceResources::prepare_on_control(
        &ResidentDeviceAssets::default(),
        editor.project(),
        1_000_000,
        &cancelled,
    )
    .unwrap();
    let definition = InstrumentDefinition {
        identity,
        second: None,
        paired_move_timing: false,
        instrument_profile: true,
        epoch: 1,
    };
    let definitions: [&dyn NativeDeviceDefinition; 2] =
        [&definition, &hex_devices::utility::UTILITY_DEFINITION];
    let registry = NativeDeviceRegistry::new(&definitions).unwrap();
    let transforms = crate::audio_transform::AudioTransformPreparation::default();
    let revision = Arc::new(
        PreparedRevision::prepare_with_prepared_audio_sources_device_resources_and_effect_registry(
            editor.project(),
            &media,
            23,
            crate::PreparedDeviceResourcesInputs {
                sine_table: Arc::new(SineTable::new()),
                previous_session: None,
                transforms: &transforms,
                resources: &resources,
                max_scan_frames: 100_000,
                cancel: &cancelled,
            },
            &registry,
            None,
        )
        .unwrap(),
    );
    assert_eq!(revision.arrangement().main_latency_frames(), 19);
    let playback = || {
        Playback::try_from_prepared_with_device_resources(Arc::clone(&revision), &resources)
            .unwrap()
    };
    let pcm: Vec<_> = (0..8192)
        .map(|frame| {
            let value = frame as f32 / 16384.0;
            [value, -value]
        })
        .collect();
    let mut pages = Pages {
        key,
        data: pcm.clone(),
        missing: false,
        requests: Vec::new(),
    };
    let commands = [
        Timed {
            offset: 0,
            command: PlaybackCommand::PlayFrom(0),
        },
        Timed {
            offset: 32,
            command: PlaybackCommand::PlayFrom(4093),
        },
        Timed {
            offset: 64,
            command: PlaybackCommand::Pause,
        },
    ];
    let mut runtime = playback();
    let mut endpoint = NoteEndpoint::default();
    let mut output = [[0.0; 2]; 80];
    let mut master = [[0.0; 2]; 80];
    let mut track_output = [[0.0; 2]; 80];
    let mut clock = [None; 80];
    let mut node_calls = Vec::new();
    {
        let mut observe = |signal, offset, frames: &[Frame]| {
            let target = match signal {
                crate::ProjectSignal::Master => &mut master,
                crate::ProjectSignal::Track(id) if id == track.value() => &mut track_output,
                crate::ProjectSignal::PreMain { .. } => return,
                other => panic!("unexpected signal {other:?}"),
            };
            target[offset..offset + frames.len()].copy_from_slice(frames);
        };
        let mut timing = |offset, frame, len, _: &crate::PreparedTempoMap| {
            for i in 0..len {
                clock[offset + i] = Some(frame + i as u64);
            }
        };
        let tracks = [track.value()];
        let mut tap = crate::ProjectOutputTap::new(&tracks, &mut observe)
            .unwrap()
            .with_timing(&mut timing);
        runtime
            .render_with_timed_transport_foreign_and_signal_observers(
                &mut output,
                &commands,
                Some(&mut pages),
                Some(&mut |identity, phase, offset, frames: &[Frame]| {
                    node_calls.push((identity, phase, offset, frames.len()))
                }),
                Some(&mut tap),
                &mut endpoint,
            )
            .unwrap();
    }
    assert_eq!(master, output);
    assert!(track_output.iter().flatten().any(|value| *value != 0.0));
    assert!(!node_calls.is_empty());
    assert!(
        node_calls
            .iter()
            .all(|(_, _, offset, len)| offset + len <= 80)
    );
    for offset in [0, 32] {
        assert!(node_calls.iter().any(|(_, _, at, _)| *at == offset));
    }
    assert_eq!(clock[0], Some(0));
    assert_eq!(clock[32], Some(4093));
    assert_eq!(clock[64], None);
    let events = &endpoint.notes;
    assert_eq!(events.len(), 4, "{events:?}");
    assert_eq!((events[0].0, events[0].1.kind), (0, On));
    assert_eq!((events[1].0, events[1].1.kind), (32, Off));
    assert_eq!((events[2].0, events[2].1.kind), (32, On));
    assert_eq!((events[3].0, events[3].1.kind), (64, Off));
    assert_eq!(events[0].1.note_id, events[1].1.note_id);
    assert_eq!(events[2].1.note_id, events[3].1.note_id);
    assert_ne!(events[0].1.note_id, events[2].1.note_id);
    assert!(pages.requests.is_empty());
    assert_eq!(&output[19..32], &pcm[..13]);
    assert_eq!(&output[51..64], &pcm[4093..4106]);

    let mut missing = Pages {
        key,
        data: pcm.clone(),
        missing: true,
        requests: Vec::new(),
    };
    let mut runtime = playback();
    let mut endpoint = NoteEndpoint::default();
    let mut output = [[9.0; 2]; 80];
    let mut missing_node_calls = 0;
    let mut missing_project_calls = 0;
    let mut project = |_, _, _: &[Frame]| missing_project_calls += 1;
    let mut tap = crate::ProjectOutputTap::new(&[], &mut project).unwrap();
    runtime
        .render_with_timed_transport_foreign_and_signal_observers(
            &mut output,
            &commands,
            Some(&mut missing),
            Some(&mut |_, _, _, _: &[Frame]| missing_node_calls += 1),
            Some(&mut tap),
            &mut endpoint,
        )
        .unwrap();
    assert!(missing_node_calls > 0 && missing_project_calls > 0);
    assert_eq!(output, [[0.0; 2]; 80]);
    assert_eq!(&endpoint.notes, events);
    assert!(missing.requests.contains(&(key, 0)));
    assert!(missing.requests.contains(&(key, 1)));
    assert!(missing.requests.iter().all(|(source, _)| *source == key));

    let mut invalid = playback();
    let mut endpoint = NoteEndpoint::default();
    let mut untouched = [[9.0; 2]; 80];
    let mut untouched_pages = Pages {
        key,
        data: pcm.clone(),
        missing: true,
        requests: Vec::new(),
    };
    let mut invalid_calls = 0;
    assert_eq!(
        invalid.render_with_timed_transport_foreign_and_signal_observers(
            &mut untouched,
            &[Timed {
                offset: 81,
                command: PlaybackCommand::Play
            }],
            Some(&mut untouched_pages),
            Some(&mut |_, _, _, _: &[Frame]| invalid_calls += 1),
            None,
            &mut endpoint,
        ),
        Err(TimedTransportError::InvalidOffset { index: 0 })
    );
    assert_eq!(untouched, [[9.0; 2]; 80]);
    assert!(untouched_pages.requests.is_empty() && endpoint.notes.is_empty() && !endpoint.rejected);
    assert!(!invalid.playing());
    assert_eq!(invalid_calls, 0);

    let mut runtime = playback();
    let mut endpoint = NoteEndpoint {
        fail_at: Some(33),
        ..Default::default()
    };
    let mut output = [[9.0; 2]; 80];
    let mut prefix_calls = 0;
    let mut project_calls = 0;
    let mut project = |_, _, _: &[Frame]| project_calls += 1;
    let mut tap = crate::ProjectOutputTap::new(&[], &mut project).unwrap();
    assert!(matches!(
        runtime.render_with_timed_transport_foreign_and_signal_observers(
            &mut output,
            &commands,
            Some(&mut pages),
            Some(&mut |_, _, offset, frames: &[Frame]| {
                assert!(offset + frames.len() <= 80);
                prefix_calls += 1;
            }),
            Some(&mut tap),
            &mut endpoint
        ),
        Err(TimedTransportError::Render { offset: 32, .. })
    ));
    assert!(endpoint.rejected);
    assert!(prefix_calls > 0 && project_calls > 0);
    assert_eq!(output, [[0.0; 2]; 80]);
}

mod note_chase {
    use super::*;

    #[test]
    fn hosted_start_policy_keeps_exact_onset_and_authored_release_without_orphan_off() {
        let (editor, identity) = fixture_with_duration(BeatTime::from_ratio(1, 32).unwrap());
        let prepared = prepare(&editor, identity, true).unwrap();
        for (destination, policy, expected_on) in [
            (375, crate::NoteChase::Off, false),
            (375, crate::NoteChase::On, true),
            (0, crate::NoteChase::Off, true),
            (750, crate::NoteChase::On, false),
        ] {
            let mut playback = SessionPlayback::new(Arc::clone(&prepared)).unwrap();
            playback
                .play_from_with_note_chase(destination, policy)
                .unwrap();
            let mut endpoint = NoteEndpoint::default();
            endpoint.render(&mut playback, &mut [[0.0; 2]; 32]).unwrap();
            assert_eq!(
                endpoint.notes.iter().any(|(_, note)| note.kind == On),
                expected_on
            );
            let onset = endpoint
                .notes
                .iter()
                .find(|(_, note)| note.kind == On)
                .map(|(_, note)| *note);
            endpoint
                .render(&mut playback, &mut [[0.0; 2]; 750])
                .unwrap();
            if let Some(onset) = onset {
                let release = endpoint
                    .notes
                    .iter()
                    .find(|(_, note)| note.kind == Off)
                    .unwrap();
                assert_eq!(release.1.note_id, onset.note_id);
                assert_eq!(release.0 as u64 + destination + 32, 750);
            } else {
                assert!(
                    endpoint.notes.is_empty(),
                    "no note-off without its admitted onset"
                );
            }
        }
    }
}

#[test]
fn selected_session_off_hosted_events_match_source_start_oracle_without_orphan_off() {
    use crate::playback::{Playback, PlaybackAction, PlaybackCommand};
    let run = |oracle, choice, explicit_launch| {
        let (mut editor, identity) = fixture();
        let track = editor.project().tracks()[0].id();
        let Created::Scene(scene) = editor
            .execute(Command::from(hex_project::ClipCommand::AddScene {
                name: "session".into(),
            }))
            .unwrap()
        else {
            panic!("scene");
        };
        editor
            .execute(Command::from(
                hex_project::ClipCommand::CreateSessionMidiClip {
                    track,
                    scene,
                    name: "window".into(),
                    source_length: BeatTime::ONE,
                },
            ))
            .unwrap();
        let window = super::super::tests::session_note_chase::fixture(oracle).snapshot();
        let hex_project::SessionCellContentSnapshot::Midi(window) =
            &window.session.cells[0].content
        else {
            panic!("window");
        };
        let mut snapshot = editor.project().snapshot();
        let hex_project::SessionCellContentSnapshot::Midi(clip) =
            &mut snapshot.session.cells[0].content
        else {
            panic!("session clip");
        };
        clip.source = window.source.clone();
        clip.playback_offset_raw = window.playback_offset_raw;
        snapshot.next_id = snapshot.next_id.max(1_000_003);
        let editor = Editor::new(Project::from_snapshot(snapshot).unwrap(), 16).unwrap();
        let prepared = prepare(&editor, identity, true).unwrap();
        let clip = prepared.session().midi_clips()[0].id;
        let mut playback = Playback::try_from_prepared_with_session(prepared).unwrap();
        if explicit_launch {
            playback
                .try_apply_action(PlaybackAction::LaunchAndPlay(
                    SessionPlaybackCommand::LaunchClipWithNoteChase {
                        clip,
                        quantization: LaunchQuantization::Immediate,
                        note_chase: choice,
                    },
                ))
                .unwrap();
        } else {
            playback
                .try_apply_action(PlaybackAction::Session(
                    SessionPlaybackCommand::LaunchClip {
                        clip,
                        quantization: LaunchQuantization::Immediate,
                    },
                ))
                .unwrap();
            let command = match choice {
                crate::NoteChase::On => PlaybackCommand::PlayFrom(0),
                crate::NoteChase::Off => PlaybackCommand::PlayFromWithNoteChase {
                    frame: 0,
                    note_chase: choice,
                    fade: crate::PlaybackStartFade::Audition,
                },
            };
            playback
                .try_apply_action(PlaybackAction::Transport(command))
                .unwrap();
        }
        let mut endpoint = NoteEndpoint::default();
        let mut events = Vec::new();
        let mut elapsed = 0;
        let mut output = [[0.0; 2]; 3_256];
        for frames in output.chunks_mut(17) {
            endpoint.next_offset = 0;
            endpoint.notes.clear();
            playback
                .render_with_foreign_processors(frames, None, None, None, &mut endpoint)
                .unwrap();
            events.extend(
                endpoint
                    .notes
                    .iter()
                    .map(|(offset, note)| (elapsed + offset, note.kind, note.pitch, note.note_id)),
            );
            elapsed += frames.len();
        }
        events
    };
    let expected = run(true, crate::NoteChase::Off, false);
    assert_eq!(
        expected.iter().map(|e| (e.0, e.1, e.2)).collect::<Vec<_>>(),
        vec![(0, On, 64), (375, Off, 64), (3_000, On, 60)]
    );
    assert_eq!(
        expected[0].3, expected[1].3,
        "real boundary gate retains its paired release"
    );
    assert_eq!(
        run(false, crate::NoteChase::Off, false),
        expected,
        "no clipped onset or orphan off, and later repeat stays eligible"
    );
    assert_eq!(
        run(false, crate::NoteChase::Off, true),
        expected,
        "public captured launch has no orphan offs and retains later repeats"
    );
    let on = run(false, crate::NoteChase::On, false);
    assert!(
        on.iter().any(|e| e.0 == 0 && e.1 == On && e.2 == 60),
        "raw On admits the clipped intro"
    );
    assert!(
        on.iter().any(|e| e.0 == 1_500 && e.1 == Off && e.2 == 60),
        "raw On retains its authored remaining gate"
    );
}

fn prepare_automated(
    ed: &Editor,
    first: ProcessorInstanceIdentity,
    second: Option<ProcessorInstanceIdentity>,
) -> Arc<PreparedRevision> {
    use std::collections::BTreeMap;

    const CLASS: [u8; 16] = [1; 16];
    const PARAMS: [hex_lattice::foreign::ForeignParameterCapability; 1] =
        [hex_lattice::foreign::ForeignParameterCapability {
            id: 7,
            steps: 0,
            normalized_base_bits: 0.5_f64.to_bits(),
        }];

    struct AutomatedInstrumentDefinition {
        inner: InstrumentDefinition,
        automated: ProcessorInstanceIdentity,
    }
    impl NativeDeviceMetadata for AutomatedInstrumentDefinition {
        fn type_id(&self) -> DeviceTypeId {
            self.inner.type_id()
        }
        fn state_version(&self) -> u32 {
            self.inner.state_version()
        }
        fn descriptors(&self) -> &'static [ParameterDescriptor] {
            self.inner.descriptors()
        }
        fn default_state(&self) -> Result<NativeDeviceState, DeviceContractError> {
            self.inner.default_state()
        }
        fn migrate_state(
            &self,
            state: &NativeDeviceState,
        ) -> Result<NativeDeviceState, DeviceContractError> {
            self.inner.migrate_state(state)
        }
        fn read_parameter(
            &self,
            state: &NativeDeviceState,
            id: ParameterId,
        ) -> Result<ParameterValue, DeviceContractError> {
            self.inner.read_parameter(state, id)
        }
        fn patch_parameter(
            &self,
            state: &NativeDeviceState,
            id: ParameterId,
            value: ParameterValue,
        ) -> Result<NativeDeviceState, DeviceContractError> {
            self.inner.patch_parameter(state, id, value)
        }
    }
    impl NativeDeviceDefinition for AutomatedInstrumentDefinition {
        fn prepare_matrix(
            &self,
            state: &NativeDeviceState,
        ) -> Result<StereoMatrix, DeviceContractError> {
            self.inner.prepare_matrix(state)
        }
        fn prepare_instance_runtime_factory(
            &self,
            identity: ProcessorInstanceIdentity,
            state: &NativeDeviceState,
            context: &DevicePreparationContext<'_>,
        ) -> Result<Option<PreparedProcessorFactory>, DeviceContractError> {
            self.inner
                .prepare_instance_runtime_factory(identity, state, context)
        }
        fn foreign_automation_source(
            &self,
            identity: ProcessorInstanceIdentity,
            _: &NativeDeviceState,
            context: &DevicePreparationContext<'_>,
        ) -> Result<Option<hex_lattice::foreign::ForeignAutomationSource<'_>>, DeviceContractError>
        {
            if identity != self.automated {
                return Ok(None);
            }
            Ok(Some(hex_lattice::foreign::ForeignAutomationSource {
                binding: hex_lattice_contract::ForeignProcessorBinding {
                    root: 1,
                    instance: identity.device_id(),
                    graph: 1,
                    epoch: self.inner.epoch,
                },
                revision: std::num::NonZeroU64::MIN,
                class: CLASS,
                sample_rate: context.sample_rate,
                quantum_frames: 8,
                dense_parameters: &[],
                unpersisted_parameters: &[],
                parameters: &PARAMS,
            }))
        }
    }

    let definition = AutomatedInstrumentDefinition {
        inner: InstrumentDefinition {
            identity: first,
            second,
            paired_move_timing: false,
            instrument_profile: true,
            epoch: 1,
        },
        automated: first,
    };
    let definitions: [&dyn NativeDeviceDefinition; 1] = [&definition];
    let registry = NativeDeviceRegistry::new(&definitions).unwrap();
    let prepared = Arc::new(
        PreparedRevision::prepare_with_effect_registry(
            ed.project(),
            &BTreeMap::new(),
            Arc::new(SineTable::new()),
            None,
            &registry,
        )
        .unwrap(),
    );
    assert!(
        prepared.arrangement().tracks()[0]
            .foreign_instrument
            .as_ref()
            .and_then(|node| node.automation.foreign())
            .is_some(),
        "first instrument must carry authored foreign automation"
    );
    prepared
}

#[test]
fn automated_instrument_follows_live_offset_loop_edits() {
    // Extend an offset loop while approaching it, then disable it after a wrap.
    // The hosted instrument stays on the same worker throughout.
    let (mut editor, instrument) = fixture();
    let set_loop = |editor: &mut Editor, start, end| {
        editor
            .execute(Command::from(hex_project::TrackCommand::SetLoopRegion {
                start,
                end,
                enabled: true,
            }))
            .unwrap();
    };
    let playback = |editor: &Editor| {
        Box::new(SessionPlayback::new(prepare_automated(editor, instrument, None)).unwrap())
    };
    let publish = |editor: &Editor, playing: &mut SessionPlayback| {
        let mut next = playback(editor);
        next.preview_stream_handoff_with_scope(playing, 128, None, &mut |_| Ok(()), true)
            .expect("preflight the live loop change");
        next.try_inherit_state_live_from(playing).unwrap();
        assert!(next.playing());
        next
    };
    set_loop(&mut editor, 64, 320);
    let mut playing = playback(&editor);
    playing.apply(SessionPlaybackCommand::Play).unwrap();
    let mut endpoint = NoteEndpoint::default();
    endpoint.render(&mut playing, &mut [[0.0; 2]; 35]).unwrap();
    let onset = endpoint.notes[0].1;
    set_loop(&mut editor, 64, 577);
    let mut extended = publish(&editor, &mut playing);
    endpoint
        .render(&mut extended, &mut [[0.0; 2]; 300])
        .unwrap();
    assert_eq!(extended.arrangement_frame(), 335);
    assert!(endpoint.notes.is_empty());
    endpoint
        .render(&mut extended, &mut [[0.0; 2]; 244])
        .unwrap();
    assert_eq!(extended.arrangement_frame(), 66);
    assert_eq!(endpoint.notes[0].0, 242);
    assert_eq!(endpoint.notes[0].1.kind, Off);
    assert_eq!(endpoint.notes[0].1.note_id, onset.note_id);
    editor
        .execute(Command::from(hex_project::TrackCommand::ToggleLoopRegion))
        .unwrap();
    let mut linear = publish(&editor, &mut extended);
    endpoint.render(&mut linear, &mut [[0.0; 2]; 512]).unwrap();
    assert_eq!(linear.arrangement_frame(), 578);
    assert_eq!(linear.performance_frame(), 1091);
    set_loop(&mut editor, 600, 640);
    let mut moved = publish(&editor, &mut linear);
    endpoint.render(&mut moved, &mut [[0.0; 2]; 64]).unwrap();
    assert_eq!(moved.arrangement_frame(), 602);
    assert_eq!(moved.performance_frame(), 1155);
}

#[test]
fn automated_loop_edits_respect_a_wrap_already_in_the_open_quantum() {
    let (mut editor, instrument) = fixture();
    let mut prepare_loop = |start, end| {
        editor
            .execute(Command::from(hex_project::TrackCommand::SetLoopRegion {
                start,
                end,
                enabled: true,
            }))
            .unwrap();
        Box::new(SessionPlayback::new(prepare_automated(&editor, instrument, None)).unwrap())
    };
    let mut playing = prepare_loop(64, 129);
    playing.apply(SessionPlaybackCommand::Play).unwrap();
    let mut endpoint = NoteEndpoint::default();
    endpoint.render(&mut playing, &mut [[0.0; 2]; 131]).unwrap();
    assert_eq!(playing.arrangement_frame(), 66);
    // The block started at 128 and wrapped at 129. Five samples remain.
    // A second edit without intervening audio cannot forget the first wrap.
    let mut extended = prepare_loop(64, 240);
    extended.try_inherit_state_live_from(&mut playing).unwrap();
    assert!(matches!(
        prepare_loop(32, 70).try_inherit_state_live_from(&mut extended),
        Err(super::super::foreign_arrangement::INCOMPATIBLE_HANDOFF)
    ));
    let mut aligned = prepare_loop(32, 71);
    aligned.try_inherit_state_live_from(&mut extended).unwrap();
    endpoint.render(&mut aligned, &mut [[0.0; 2]; 6]).unwrap();
    assert_eq!(aligned.arrangement_frame(), 33);
}

#[test]
fn loop_edit_accepts_inactive_linear_range_mixed_automation_and_silent_track() {
    use hex_project::LoopRegion;

    // Case 1: Automated VST3 instrument playing linearly past a loop's end
    // (as in ToggleLoopRegion after frame 404480 > loop.end). Neither old nor
    // new loop is active at the cursor, so zero wraps occur and handoff succeeds.
    let (mut editor, first) = fixture();
    let mut playing = SessionPlayback::new(prepare_automated(&editor, first, None)).unwrap();
    playing.apply(SessionPlaybackCommand::Play).unwrap();
    let mut endpoint = NoteEndpoint::default();
    let mut block = [[0.0; 2]; 32];
    for _ in 0..4 {
        endpoint.next_offset = 0;
        playing
            .render_with_foreign_processors(&mut block, None, None, None, &mut endpoint)
            .unwrap();
    }
    assert_eq!(playing.arrangement_frame(), 128);
    let behind_cursor = LoopRegion::new(0, 64, true).unwrap();
    editor
        .execute(Command::from(hex_project::TrackCommand::SetLoopRegion {
            start: behind_cursor.start(),
            end: behind_cursor.end(),
            enabled: true,
        }))
        .unwrap();
    let mut candidate = SessionPlayback::new(prepare_automated(&editor, first, None)).unwrap();
    candidate
        .try_inherit_state_live_from(&mut playing)
        .expect("enabling a loop behind the linear first-pass cursor must succeed");
    assert_eq!(candidate.arrangement_frame(), 128);
    assert_eq!(candidate.active_loop_region(), None);

    // Case 2: The new range can start away from zero. It must still be long
    // enough to keep two wraps out of one instrument quantum.
    let active_offset = LoopRegion::new(64, 512, true).unwrap();
    editor
        .execute(Command::from(hex_project::TrackCommand::SetLoopRegion {
            start: active_offset.start(),
            end: active_offset.end(),
            enabled: true,
        }))
        .unwrap();
    let mut offset_candidate =
        Box::new(SessionPlayback::new(prepare_automated(&editor, first, None)).unwrap());
    offset_candidate
        .try_inherit_state_live_from(&mut candidate)
        .unwrap();
    assert_eq!(offset_candidate.active_loop_region(), Some(active_offset));
    editor
        .execute(Command::from(hex_project::TrackCommand::SetLoopRegion {
            start: 130,
            end: 134,
            enabled: true,
        }))
        .unwrap();
    let mut short =
        Box::new(SessionPlayback::new(prepare_automated(&editor, first, None)).unwrap());
    assert!(matches!(
        short.try_inherit_state_live_from(&mut offset_candidate),
        Err(super::super::foreign_arrangement::INCOMPATIBLE_HANDOFF)
    ));

    // Case 3: Mixed automated + unautomated VST3 instruments enabling a
    // compatible first-pass loop (start == 0, cursor < end) must succeed.
    let (mut mixed_editor, automated_id) = fixture();
    let Created::Track(second_track) = mixed_editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
            name: "pad".into(),
        }))
        .unwrap()
    else {
        panic!("second track");
    };
    mixed_editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertInstrument {
                track: second_track,
                state: NativeDeviceState::new(VST3, 1, vec![19]).unwrap(),
            },
        ))
        .unwrap();
    let second_device = mixed_editor
        .project()
        .track(second_track)
        .unwrap()
        .instrument()
        .unwrap();
    let unautomated_id = ProcessorInstanceIdentity::new(
        ProcessorChainOwner::Track(second_track.value()),
        second_device.id().value(),
    )
    .unwrap();
    struct MultiEndpoint;
    impl hex_lattice::foreign::ForeignProcessors for MultiEndpoint {
        fn process_segment(
            &mut self,
            _: ForeignProcessorNode<'_>,
            _: usize,
            frames: &mut [Frame],
            _: Option<&dyn hex_lattice::NativeInstrumentClock>,
        ) -> Result<(), DeviceContractError> {
            frames.fill([0.0; 2]);
            Ok(())
        }
        fn process_segment_with_notes(
            &mut self,
            _: ForeignProcessorNode<'_>,
            _: usize,
            frames: &mut [Frame],
            _: &[hex_lattice_contract::ForeignParameterPoint],
            _: &[hex_lattice::foreign::ForeignNote],
            _: Option<&dyn hex_lattice::NativeInstrumentClock>,
        ) -> Result<(), DeviceContractError> {
            frames.fill([0.0; 2]);
            Ok(())
        }
        fn reject_callback(&mut self) {}
    }
    let mut mixed_playing = SessionPlayback::new(prepare_automated(
        &mixed_editor,
        automated_id,
        Some(unautomated_id),
    ))
    .unwrap();
    mixed_playing.apply(SessionPlaybackCommand::Play).unwrap();
    let mut multi = MultiEndpoint;
    mixed_playing
        .render_with_foreign_processors(&mut block, None, None, None, &mut multi)
        .unwrap();
    let compatible = LoopRegion::new(0, 512, true).unwrap();
    mixed_editor
        .execute(Command::from(hex_project::TrackCommand::SetLoopRegion {
            start: compatible.start(),
            end: compatible.end(),
            enabled: true,
        }))
        .unwrap();
    let mut mixed_next = SessionPlayback::new(prepare_automated(
        &mixed_editor,
        automated_id,
        Some(unautomated_id),
    ))
    .unwrap();
    mixed_next
        .try_inherit_state_live_from(&mut mixed_playing)
        .expect(
            "mixed automated + unautomated vst3 instruments must accept a compatible loop edit",
        );

    // Case 4: Unautomated VST3 instrument on RouteOwner::Silence must accept
    // a live loop toggle.
    let (mut silent_editor, silent_id) = fixture();
    let silent_initial = prepare(&silent_editor, silent_id, true).unwrap();
    let mut silent_playing = SessionPlayback::new(silent_initial).unwrap();
    silent_playing.route_state.routes[0].owner = super::super::RouteOwner::Silence;
    silent_playing.apply(SessionPlaybackCommand::Play).unwrap();
    endpoint.next_offset = 0;
    silent_playing
        .render_with_foreign_processors(&mut block, None, None, None, &mut endpoint)
        .unwrap();
    silent_editor
        .execute(Command::from(hex_project::TrackCommand::SetLoopRegion {
            start: 64,
            end: 512,
            enabled: true,
        }))
        .unwrap();
    let mut silent_next =
        SessionPlayback::new(prepare(&silent_editor, silent_id, true).unwrap()).unwrap();
    silent_next
        .try_inherit_state_live_from(&mut silent_playing)
        .expect("unautomated vst3 instrument on a silent route must accept a live loop edit");
}

#[test]
fn live_loop_edit_succeeds_with_both_vst3_and_native_mutable_instrument() {
    use hex_lattice_contract::NativeDeviceMetadata;
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Track(vst_track) = editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
            name: "vst".into(),
        }))
        .unwrap()
    else {
        panic!("vst track");
    };
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertInstrument {
                track: vst_track,
                state: NativeDeviceState::new(VST3, 1, vec![19]).unwrap(),
            },
        ))
        .unwrap();
    let vst_device = editor
        .project()
        .track(vst_track)
        .unwrap()
        .instrument()
        .unwrap();
    let identity = ProcessorInstanceIdentity::new(
        ProcessorChainOwner::Track(vst_track.value()),
        vst_device.id().value(),
    )
    .unwrap();
    let clip_length = BeatTime::from_ratio(1, 2).unwrap();
    let Created::Clip(vst_clip) = editor
        .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
            track: vst_track,
            start: BeatTime::ZERO,
            length: clip_length,
        }))
        .unwrap()
    else {
        panic!("vst clip");
    };
    // 0..1_500 frames at 48 kHz / 120 BPM.
    editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
            clip: vst_clip,
            start: BeatTime::ZERO,
            duration: BeatTime::from_ratio(1, 16).unwrap(),
            pitch: 60,
            channel: 0,
            velocity: 100,
        }))
        .unwrap();

    let Created::Track(fm_track) = editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
            name: "fm".into(),
        }))
        .unwrap()
    else {
        panic!("fm track");
    };
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertInstrument {
                track: fm_track,
                state: hex_devices::operator_state::OPERATOR_METADATA
                    .default_state()
                    .unwrap(),
            },
        ))
        .unwrap();
    let Created::Clip(fm_clip) = editor
        .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
            track: fm_track,
            start: BeatTime::ZERO,
            length: clip_length,
        }))
        .unwrap()
    else {
        panic!("fm clip");
    };
    // 0..3_000 frames: held at the pass-0 cut (frame 1_000).
    editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
            clip: fm_clip,
            start: BeatTime::ZERO,
            duration: BeatTime::from_ratio(1, 8).unwrap(),
            pitch: 48,
            channel: 0,
            velocity: 100,
        }))
        .unwrap();
    // 3_750..6_750 frames: held at the pass-1 cut (frame 4_500) and spans the moved loop start (6_000).
    editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
            clip: fm_clip,
            start: BeatTime::from_ratio(5, 32).unwrap(),
            duration: BeatTime::from_ratio(1, 8).unwrap(),
            pitch: 52,
            channel: 0,
            velocity: 100,
        }))
        .unwrap();
    // 7_500..8_250 frames: inside the moved loop (6_000..9_000), leaving a release tail at 8_300.
    editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
            clip: fm_clip,
            start: BeatTime::from_ratio(5, 16).unwrap(),
            duration: BeatTime::from_ratio(1, 32).unwrap(),
            pitch: 55,
            channel: 0,
            velocity: 100,
        }))
        .unwrap();

    editor
        .execute(Command::from(hex_project::TrackCommand::SetLoopRegion {
            start: 0,
            end: 3_000,
            enabled: true,
        }))
        .unwrap();

    let initial = prepare(&editor, identity, true).unwrap();
    let mut playing = SessionPlayback::new(Arc::clone(&initial)).unwrap();
    let mut reference = SessionPlayback::new(initial).unwrap();
    let mut reference_endpoint = NoteEndpoint::default();
    reference.apply(SessionPlaybackCommand::Play).unwrap();
    reference_endpoint
        .render(&mut reference, &mut [[0.0; 2]; 1_000])
        .unwrap();
    let mut endpoint = NoteEndpoint::default();
    playing.apply(SessionPlaybackCommand::Play).unwrap();
    endpoint
        .render(&mut playing, &mut vec![[0.0; 2]; 1_000])
        .unwrap();
    let [(0, vst_onset)] = endpoint.notes.as_slice() else {
        panic!("expected one held vst3 onset");
    };
    let vst_onset = *vst_onset;
    assert!(vst_onset.kind == On);
    assert!(
        playing.mutable_instruments[1]
            .as_ref()
            .unwrap()
            .proofs()
            .any(|proof| !proof.note_off_sent),
        "native mutable instrument must have a held note at the pass-0 edit"
    );

    let native_before = playing.mutable_instruments[1]
        .as_ref()
        .unwrap()
        .proofs()
        .find(|proof| !proof.note_off_sent)
        .unwrap();

    // Move loop forward to 3_000..5_500 on pass 0.
    editor
        .execute(Command::from(hex_project::TrackCommand::SetLoopRegion {
            start: 3_000,
            end: 5_500,
            enabled: true,
        }))
        .unwrap();
    let rev2 = prepare(&editor, identity, true).unwrap();
    let mut strict = SessionPlayback::new(Arc::clone(&rev2)).unwrap();
    assert_eq!(
        strict.try_inherit_state_from(&mut playing),
        Err(SessionPlaybackError::MutableInstrumentLoopBoundsActive)
    );
    let mut moved = SessionPlayback::new(rev2).unwrap();
    moved
        .preview_stream_handoff_with_scope(&mut playing, 256, None, &mut |_| Ok(()), true)
        .expect("stream preflight must admit live loop edit");
    moved
        .try_inherit_state_live_from(&mut playing)
        .expect("live loop edit must succeed with active vst3 + native mutable instruments");
    assert_eq!(moved.arrangement_frame(), 1_000);
    assert_eq!(
        moved.loop_region(),
        Some(hex_project::LoopRegion::new(3_000, 5_500, true).unwrap())
    );

    // Both instruments retain their sounding occurrences. The native PCM
    // matches an untouched runtime until the first possible old wrap.
    let mut actual = [[0.0; 2]; 600];
    let mut expected = actual;
    endpoint.render(&mut moved, &mut actual).unwrap();
    reference_endpoint
        .render(&mut reference, &mut expected)
        .unwrap();
    assert_eq!(
        actual, expected,
        "scope release changed sounding native PCM"
    );
    assert_eq!(
        endpoint.notes,
        [(
            500,
            hex_lattice::foreign::ForeignNote {
                kind: Off,
                value: 0,
                ..vst_onset
            }
        )]
    );
    let native_after = moved.mutable_instruments[1]
        .as_ref()
        .unwrap()
        .proofs()
        .find(|proof| proof.id == native_before.id)
        .unwrap();
    assert!(!native_after.note_off_sent);
    assert_eq!(native_after.gate_end_frame, native_before.gate_end_frame);

    // Advance past 5_500 (wrapping to 3_000 on pass 1) to frame 4_500.
    endpoint
        .render(&mut moved, &mut vec![[0.0; 2]; (5_500 - 1_600) + 1_500])
        .unwrap();
    assert_eq!(moved.arrangement_loop_state().pass, 1);
    assert_eq!(moved.arrangement_frame(), 4_500);
    assert!(
        moved.mutable_instruments[1]
            .as_ref()
            .unwrap()
            .proofs()
            .any(|proof| !proof.note_off_sent),
        "native mutable instrument must have a held note at the pass-1 edit"
    );

    let native_second = moved.mutable_instruments[1]
        .as_ref()
        .unwrap()
        .proofs()
        .find(|proof| !proof.note_off_sent)
        .unwrap();
    assert_eq!(
        native_second.gate_end_frame,
        moved.performance_frame() + 1_000
    );
    let natural_deadline = moved.performance_frame() + 2_250;

    // Move loop forward again to 6_000..9_000 while on pass 1 before 6_000.
    editor
        .execute(Command::from(hex_project::TrackCommand::SetLoopRegion {
            start: 6_000,
            end: 9_000,
            enabled: true,
        }))
        .unwrap();
    let mut moved2 = SessionPlayback::new(prepare(&editor, identity, true).unwrap()).unwrap();
    moved2
        .preview_stream_handoff_with_scope(&mut moved, 256, None, &mut |_| Ok(()), true)
        .expect("stream preflight must admit pass-1 forward loop edit");
    moved2
        .try_inherit_state_live_from(&mut moved)
        .expect("pass-1 live loop edit must succeed");
    assert_eq!(moved2.arrangement_frame(), 4_500);
    assert_eq!(
        moved2.loop_region(),
        Some(hex_project::LoopRegion::new(6_000, 9_000, true).unwrap())
    );

    // Render linearly past the old loop end (5_500), across the new loop start
    // (6_000, spanned by the note at 3_750..6_750), to past the new loop end
    // (9_000), verifying it respects the new scope bar and wraps to 6_000.
    let retained = moved2.mutable_instruments[1]
        .as_ref()
        .unwrap()
        .proofs()
        .find(|proof| proof.id == native_second.id)
        .unwrap();
    assert!(!retained.note_off_sent);
    assert_eq!(retained.gate_end_frame, natural_deadline);
    let mut rendered = vec![[0.0; 2]; 4_700];
    for chunk in rendered[..2_250].chunks_mut(127) {
        endpoint.render(&mut moved2, chunk).unwrap();
    }
    assert!(
        rendered[1_000..2_250]
            .iter()
            .flatten()
            .any(|sample| sample.abs() > 0.0001),
        "native gate must sound beyond the old loop end"
    );
    assert!(
        moved2.mutable_instruments[1]
            .as_ref()
            .unwrap()
            .proofs()
            .any(|proof| proof.id == native_second.id && !proof.note_off_sent)
    );
    endpoint
        .render(&mut moved2, &mut rendered[2_250..2_251])
        .unwrap();
    assert!(
        moved2.mutable_instruments[1]
            .as_ref()
            .unwrap()
            .proofs()
            .any(|proof| proof.id == native_second.id && proof.note_off_sent)
    );
    for chunk in rendered[2_251..].chunks_mut(257) {
        endpoint.render(&mut moved2, chunk).unwrap();
    }
    assert!(
        moved2.mutable_instruments[1]
            .as_ref()
            .unwrap()
            .proofs()
            .any(|proof| proof.signature.key().loop_pass == 2
                && proof.id != native_second.id
                && !proof.note_off_sent)
    );
    assert_eq!(moved2.arrangement_loop_state().pass, 2);
    assert_eq!(moved2.arrangement_frame(), 6_200);

    // Advance into the release tail of the short note at 7_500..8_250 (no held note).
    endpoint
        .render(&mut moved2, &mut vec![[0.0; 2]; 2_100])
        .unwrap();
    assert_eq!(moved2.arrangement_frame(), 8_300);
    let fm_runtime = moved2.mutable_instruments[1].as_ref().unwrap();
    assert!(
        !fm_runtime.committed_is_quiescent()
            && fm_runtime.proofs().all(|proof| proof.note_off_sent),
        "only a release tail should remain"
    );

    // Disabling the loop during a release tail must also succeed and play linearly past 9_000.
    editor
        .execute(Command::from(hex_project::TrackCommand::SetLoopRegion {
            start: 6_000,
            end: 9_000,
            enabled: false,
        }))
        .unwrap();
    let mut disabled = SessionPlayback::new(prepare(&editor, identity, true).unwrap()).unwrap();
    disabled
        .try_inherit_state_live_from(&mut moved2)
        .expect("disabling loop during release tail must succeed");
    endpoint
        .render(&mut disabled, &mut vec![[0.0; 2]; 1_000])
        .unwrap();
    assert_eq!(disabled.arrangement_frame(), 9_300);
}

#[test]
fn confirmed_track_and_return_latency_inserts_keep_playing_vst3_instrument_gates() {
    let (mut editor, identity) = fixture();
    let Created::Track(audio_track) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "audio".into(),
        }))
        .unwrap()
    else {
        panic!("audio track");
    };
    let Created::ReturnTrack(return_track) = editor
        .execute(Command::from(hex_project::TrackCommand::AddReturnTrack {
            name: "return".into(),
        }))
        .unwrap()
    else {
        panic!("return track");
    };
    let instrument_track = editor.project().tracks()[0].id();
    let before = prepare(&editor, identity, true).unwrap();
    let limiter =
        crate::default_native_device_state(DeviceTypeId::from_static("hex.limiter")).unwrap();

    for target in [
        // Undoing a track deletion can restore both the latency and the
        // track itself, shifting the playing instrument's row.
        Command::from(hex_project::TrackCommand::InsertTrackWithDevice {
            name: "restored".into(),
            before_track: Some(instrument_track),
            slot: hex_project::TrackDeviceSlot::Effect,
            state: limiter.clone(),
        }),
        Command::from(hex_project::DeviceCommand::InsertDevice {
            track: audio_track,
            before: None,
            state: limiter.clone(),
        }),
        Command::from(hex_project::DeviceCommand::InsertDevice {
            track: instrument_track,
            before: None,
            state: limiter.clone(),
        }),
        Command::from(hex_project::DeviceCommand::InsertReturnDevice {
            return_track,
            before: None,
            state: limiter.clone(),
        }),
    ] {
        let mut branch = Editor::new(editor.project().clone(), 16).unwrap();
        branch.execute(target).unwrap();
        let after = prepare(&branch, identity, true).unwrap();
        assert!(
            after.arrangement().main_latency_frames() > before.arrangement().main_latency_frames()
        );

        let mut playing = SessionPlayback::new(Arc::clone(&before)).unwrap();
        let mut endpoint = NoteEndpoint::default();
        playing.apply(SessionPlaybackCommand::Play).unwrap();
        endpoint.render(&mut playing, &mut [[0.0; 2]; 32]).unwrap();
        assert_eq!(endpoint.notes.len(), 1);
        assert!(endpoint.notes[0].1.kind == On);

        let mut unapproved = SessionPlayback::new(Arc::clone(&after)).unwrap();
        unapproved.handoff_policy.require_continuous_insert = true;
        assert!(matches!(
            unapproved.try_inherit_state_live_from(&mut playing),
            Err(SessionPlaybackError::DeviceInsertNeedsConfirmation)
        ));

        playing.set_playing_at_device_insert_cut(false);
        let mut confirmed = SessionPlayback::new(after).unwrap();
        confirmed
            .try_inherit_state_at_device_insert_cut(&mut playing)
            .expect("confirmed latency insert must keep playing VST3 instrument gates");
        assert_eq!(confirmed.performance_frame(), 32);
        assert_eq!(confirmed.arrangement_frame(), 32);
        confirmed.set_playing_at_device_insert_cut(true);

        // Held note gate must stay intact and release at its original deadline.
        endpoint.notes.clear();
        endpoint
            .render(&mut confirmed, &mut vec![[0.0; 2]; 24_000])
            .unwrap();
        assert!(
            endpoint.notes.iter().any(|note| note.1.kind == Off),
            "preserved VST3 instrument gate must still emit its note-off"
        );
    }
}

#[test]
fn live_vst3_instrument_insert_on_existing_midi_track_and_native_synth_replacement_request_cut() {
    for with_native_synth in [false, true] {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        let Created::Track(track) = editor
            .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
                name: "midi".into(),
            }))
            .unwrap()
        else {
            panic!("midi track");
        };
        if with_native_synth {
            let vector = hex_devices::operator_state::OPERATOR_METADATA
                .default_state()
                .unwrap();
            editor
                .execute(Command::from(hex_project::DeviceCommand::LoadInstrument {
                    track,
                    replacing: None,
                    state: vector,
                    device_name: "vector".into(),
                }))
                .unwrap();
        }
        let Created::Clip(clip) = editor
            .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
                track,
                start: BeatTime::ZERO,
                length: BeatTime::from_quarters(2).unwrap(),
            }))
            .unwrap()
        else {
            panic!("clip");
        };
        editor
            .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
                clip,
                pitch: 60,
                start: BeatTime::ZERO,
                duration: BeatTime::from_quarters(1).unwrap(),
                velocity: 100,
                channel: 0,
            }))
            .unwrap();

        let previous = Arc::new(
            PreparedRevision::prepare(
                editor.project(),
                &std::collections::BTreeMap::new(),
                Arc::new(SineTable::new()),
                None,
            )
            .unwrap(),
        );
        let replacing = editor
            .project()
            .track(track)
            .unwrap()
            .instrument()
            .map(|i| i.id());
        editor
            .execute(Command::from(hex_project::DeviceCommand::LoadInstrument {
                track,
                replacing,
                state: NativeDeviceState::new(VST3, 1, vec![19]).unwrap(),
                device_name: "synth".into(),
            }))
            .unwrap();
        let foreign = editor
            .project()
            .track(track)
            .unwrap()
            .instrument()
            .unwrap()
            .id();
        let identity = ProcessorInstanceIdentity::new(
            ProcessorChainOwner::Track(track.value()),
            foreign.value(),
        )
        .unwrap();
        let after = prepare(&editor, identity, true).unwrap();

        let mut playing = SessionPlayback::new(previous).unwrap();
        playing.apply(SessionPlaybackCommand::Play).unwrap();
        playing.render(&mut [[0.0; 2]; 64]).unwrap();

        let mut unapproved = SessionPlayback::new(Arc::clone(&after)).unwrap();
        unapproved.handoff_policy.require_continuous_insert = true;
        assert!(
            matches!(
                unapproved.try_inherit_state_live_from(&mut playing),
                Err(SessionPlaybackError::DeviceInsertNeedsConfirmation)
            ),
            "with_native_synth={with_native_synth}: inserting VST3 instrument while playing must offer cut instead of INCOMPATIBLE_HANDOFF"
        );

        playing.set_playing_at_device_insert_cut(false);
        let mut confirmed = SessionPlayback::new(after).unwrap();
        confirmed
            .try_inherit_state_at_device_insert_cut(&mut playing)
            .expect("confirmed VST3 instrument insert must succeed");
        assert_eq!(confirmed.performance_frame(), 64);
    }
}

#[derive(Default)]
struct MultiEndpoint {
    left: Option<u64>,
    notes: Vec<(u64, usize, hex_lattice::foreign::ForeignNote)>,
}

impl ForeignProcessors for MultiEndpoint {
    fn process_segment(
        &mut self,
        _: ForeignProcessorNode<'_>,
        _: usize,
        _: &mut [Frame],
        _: Option<&dyn hex_lattice::NativeInstrumentClock>,
    ) -> Result<(), DeviceContractError> {
        Ok(())
    }

    fn process_segment_with_notes(
        &mut self,
        node: ForeignProcessorNode<'_>,
        offset: usize,
        frames: &mut [Frame],
        _: &[hex_lattice_contract::ForeignParameterPoint],
        notes: &[hex_lattice::foreign::ForeignNote],
        _: Option<&dyn hex_lattice::NativeInstrumentClock>,
    ) -> Result<(), DeviceContractError> {
        self.notes
            .extend(notes.iter().map(|note| (node.device_id, offset, *note)));
        frames.fill(match self.left {
            Some(left) if left == node.device_id => [0.25, 0.0],
            Some(_) => [0.0, 0.25],
            None => [0.25; 2],
        });
        Ok(())
    }
    fn reject_callback(&mut self) {}
}

impl MultiEndpoint {
    fn render(
        &mut self,
        playback: &mut SessionPlayback,
        frames: &mut [Frame],
    ) -> Result<(), SessionPlaybackError> {
        playback.render_with_foreign_processors(frames, None, None, None, self)
    }
}

fn add_second_synth(editor: &mut Editor) -> (hex_project::TrackId, ProcessorInstanceIdentity) {
    let Created::Track(track1) = editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
            name: "second".into(),
        }))
        .unwrap()
    else {
        panic!("second track");
    };
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertInstrument {
                track: track1,
                state: NativeDeviceState::new(VST3, 1, vec![19]).unwrap(),
            },
        ))
        .unwrap();
    let inst1 = editor
        .project()
        .track(track1)
        .unwrap()
        .instrument()
        .unwrap()
        .id();
    let second_id =
        ProcessorInstanceIdentity::new(ProcessorChainOwner::Track(track1.value()), inst1.value())
            .unwrap();
    let Created::Clip(clip1) = editor
        .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
            track: track1,
            start: BeatTime::ZERO,
            length: BeatTime::from_ratio(1, 1).unwrap(),
        }))
        .unwrap()
    else {
        panic!("second clip");
    };
    editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
            clip: clip1,
            start: BeatTime::ZERO,
            duration: BeatTime::from_ratio(1, 1).unwrap(),
            pitch: 64,
            channel: 0,
            velocity: 90,
        }))
        .unwrap();
    (track1, second_id)
}

#[test]
fn live_utility_insert_and_gain_changes_preserve_grouped_vst3_playback() {
    use hex_devices::utility::{UTILITY_DEFINITION, parameter::GAIN};
    use hex_lattice_contract::NativeDeviceMetadata;
    let (mut editor, identity) = fixture_at_rate(44_100, BeatTime::ONE);
    let track = editor.project().tracks()[0].id();
    editor
        .execute(Command::from(hex_project::TrackCommand::GroupTracks {
            tracks: hex_project::TrackSelectionIds::new(&[track]).unwrap(),
            name: "bus".into(),
        }))
        .unwrap();
    // A concurrent pitch correction on another native voice forces the
    // confirmed insert through the unproven-chase fallback. Silence that
    // track at the mixer so the PCM oracle measures only the VST3 chain.
    let Created::Track(native) = editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
            name: "fm".into(),
        }))
        .unwrap()
    else {
        panic!("native")
    };
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertInstrument {
                track: native,
                state: hex_devices::operator_state::OPERATOR_METADATA
                    .default_state()
                    .unwrap(),
            },
        ))
        .unwrap();
    editor
        .execute(Command::from(hex_project::TrackCommand::SetTrackGains {
            gains: vec![(native, 0.0)],
        }))
        .unwrap();
    let Created::Clip(clip) = editor
        .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
            track: native,
            start: BeatTime::ZERO,
            length: BeatTime::ONE,
        }))
        .unwrap()
    else {
        panic!("clip")
    };
    editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
            clip,
            start: BeatTime::ZERO,
            duration: BeatTime::ONE,
            pitch: 60,
            channel: 0,
            velocity: 100,
        }))
        .unwrap();
    let note = editor.project().track(native).unwrap().midi_clips()[0].notes()[0].id();
    let mut playing = SessionPlayback::new(prepare(&editor, identity, true).unwrap()).unwrap();
    let mut endpoint = MultiEndpoint::default();
    let mut block = [[0.0; 2]; 128];
    playing.apply(SessionPlaybackCommand::Play).unwrap();
    endpoint.render(&mut playing, &mut block).unwrap();
    let onset = endpoint.notes[0].2;
    assert_eq!(block[127], [0.25; 2]);
    endpoint.notes.clear();

    editor
        .execute(Command::from(hex_project::MidiCommand::UpdateMidiNote {
            note,
            start: BeatTime::ZERO,
            duration: BeatTime::ONE,
            pitch: 61,
            channel: 0,
            velocity: 100,
        }))
        .unwrap();
    let base = UTILITY_DEFINITION.default_state().unwrap();
    let Created::Device(device) = editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: base.clone(),
        }))
        .unwrap()
    else {
        panic!("utility")
    };
    let mut next = SessionPlayback::new(prepare(&editor, identity, true).unwrap()).unwrap();
    let mut strict = SessionPlayback::new(Arc::clone(&next.revision)).unwrap();
    assert_eq!(
        strict.try_inherit_state_from(&mut playing),
        Err(SessionPlaybackError::MutableInstrumentChase)
    );
    next.preview_stream_device_insert(&mut playing, 128, 256, true, &mut |_| Ok(()))
        .unwrap();
    endpoint.render(&mut playing, &mut block).unwrap();
    playing.set_playing_at_device_insert_cut(false);
    next.try_inherit_state_at_device_insert_cut(&mut playing)
        .unwrap();
    next.set_playing_at_device_insert_cut(true);
    playing = next;
    endpoint.render(&mut playing, &mut block).unwrap();
    assert_eq!(block[127], [0.25; 2]);

    for (gain, reset) in [(0.5, false), (0.125, true), (1.0, false)] {
        let old = editor.project_arc();
        let state = UTILITY_DEFINITION
            .patch_parameter(&base, GAIN, ParameterValue::Float(gain))
            .unwrap();
        editor
            .execute(Command::from(
                hex_project::DeviceCommand::ReplaceDeviceState { device, state },
            ))
            .unwrap();
        let revision = PreparedRevision::try_prepare_resident_incremental(
            &old,
            editor.project(),
            &playing.revision,
        )
        .unwrap()
        .expect("native effect parameter delta");
        let mut next = SessionPlayback::new(Arc::new(revision)).unwrap();
        if reset {
            next.request_live_restart();
        }
        let cursor = playing.performance_frame();
        next.preview_stream_handoff_with_scope(&mut playing, 128, None, &mut |_| Ok(()), true)
            .unwrap();
        next.try_inherit_state_live_from(&mut playing).unwrap();
        assert_eq!(next.performance_frame(), cursor);
        for _ in 0..4 {
            endpoint.render(&mut next, &mut block).unwrap();
        }
        assert!(
            (block[127][0] - gain * 0.25).abs() < 1e-5,
            "{gain}: {:?}",
            block[127]
        );
        assert!(endpoint.notes.is_empty());
        playing = next;
    }
    endpoint
        .render(&mut playing, &mut vec![[0.0; 2]; 22_100])
        .unwrap();
    assert!(
        endpoint
            .notes
            .iter()
            .any(|(_, _, n)| n.kind == Off && n.note_id == onset.note_id)
    );
    assert!(!endpoint.notes.iter().any(|(_, _, n)| n.kind == On));
}

#[test]
fn isolate_solo_on_grouped_audio_preserves_unrelated_vst3_gates() {
    use hex_lattice_contract::NativeDeviceMetadata;
    use hex_project::TrackSelectionIds;
    let mut f = crate::signal_graph::tests::fixture_at_rate(&[&[], &[], &[]], 8192, 44_100);
    let [a, b, key] = [f.tracks[0], f.tracks[1], f.tracks[2]];
    for (track, pcm) in [(a, [0.125, 0.0]), (b, [0.0, 0.125]), (key, [0.0625; 2])] {
        let asset = f.editor.project().track(track).unwrap().clips()[0].asset();
        f.media
            .insert(asset, crate::Audio::new(44_100, vec![pcm; 8192]).unwrap());
    }
    let editor = &mut f.editor;
    editor
        .execute(Command::from(hex_project::TrackCommand::GroupTracks {
            tracks: TrackSelectionIds::new(&f.tracks).unwrap(),
            name: "bus".into(),
        }))
        .unwrap();
    let Created::Device(device) = editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track: a,
            before: None,
            state: hex_devices::compressor::COMPRESSOR_DEFINITION
                .default_state()
                .unwrap(),
        }))
        .unwrap()
    else {
        panic!("compressor")
    };
    editor
        .execute(Command::from(hex_project::RoutingCommand::SetSidechain {
            device,
            source: Some(key),
        }))
        .unwrap();
    let (_, identity) = add_second_synth(editor);
    let initial =
        prepare_instruments_with_media(editor, identity, None, true, 1, &f.media).unwrap();
    for restart in [false, true] {
        let mut editor = Editor::new(editor.project().clone(), 8).unwrap();
        let mut playing = SessionPlayback::new(Arc::clone(&initial)).unwrap();
        let mut endpoint = MultiEndpoint::default();
        playing
            .play_from_with_note_chase(128, crate::NoteChase::On)
            .unwrap();
        let mut frames = [[0.0; 2]; 128];
        endpoint.render(&mut playing, &mut frames).unwrap();
        assert!(endpoint.notes.iter().any(|(_, _, n)| n.kind == On));
        endpoint.notes.clear();
        for (track, channel) in [(b, 1), (a, 0), (b, 1)] {
            let previous = editor.project_arc();
            editor
                .execute(Command::from(
                    hex_project::TrackCommand::IsolateSoloTracks {
                        tracks: TrackSelectionIds::new(&[track]).unwrap(),
                    },
                ))
                .unwrap();
            let revision = PreparedRevision::try_prepare_resident_incremental(
                &previous,
                editor.project(),
                &playing.revision,
            )
            .unwrap()
            .unwrap();
            let mut next = SessionPlayback::new(Arc::new(revision)).unwrap();
            if restart {
                // Exercise the same reset planner used when native history cannot transfer.
                next.request_live_restart();
            }
            let cursor = playing.performance_frame();
            next.preview_stream_handoff_with_scope(&mut playing, 128, None, &mut |_| Ok(()), true)
                .unwrap();
            next.try_inherit_state_live_from(&mut playing).unwrap();
            assert_eq!(next.performance_frame(), cursor);
            endpoint.render(&mut next, &mut frames).unwrap();
            let sample = frames[127];
            assert!(
                sample[channel] > 0.0 && sample[1 - channel] == 0.0,
                "{sample:?}"
            );
            assert!(endpoint.notes.is_empty(), "retriggered a held instrument");
            playing = next;
        }
    }
}

#[test]
fn live_solo_switch_changes_rendered_instrument_during_sustained_notes() {
    for session in [false, true] {
        let (mut editor, first, clip) = session_held_note_project();
        let a = editor.project().tracks()[0].id();
        let left = editor
            .project()
            .track(a)
            .unwrap()
            .instrument()
            .unwrap()
            .id()
            .value();
        let (b, second) = add_second_synth(&mut editor);
        editor
            .execute(Command::from(hex_project::TrackCommand::SetLoopRegion {
                start: 0,
                end: 4096,
                enabled: true,
            }))
            .unwrap();
        let solo = |track| {
            Command::from(hex_project::TrackCommand::ToggleSolo {
                track,
                exclusive: true,
            })
        };
        editor.execute(solo(a)).unwrap();
        let mut playing = SessionPlayback::new(
            prepare_instruments(&editor, first, Some(second), true, 1).unwrap(),
        )
        .unwrap();
        if session {
            playing
                .apply(SessionPlaybackCommand::LaunchClip {
                    clip,
                    quantization: LaunchQuantization::Immediate,
                })
                .unwrap();
            playing.apply(SessionPlaybackCommand::Play).unwrap();
        } else {
            playing
                .play_from_with_note_chase(128, crate::NoteChase::On)
                .unwrap();
        }
        let mut endpoint = MultiEndpoint {
            left: Some(left),
            ..Default::default()
        };
        let mut frames = [[0.0; 2]; 128];
        endpoint.render(&mut playing, &mut frames).unwrap();
        assert_eq!(frames[127], [0.25, 0.0]);
        let note = editor.project().track(b).unwrap().midi_clips()[0].notes()[0].id();
        let shorten = Command::from(hex_project::MidiCommand::UpdateMidiNote {
            note,
            start: BeatTime::ZERO,
            duration: BeatTime::from_ratio(1, 2).unwrap(),
            pitch: 64,
            channel: 0,
            velocity: 90,
        });
        let mut previous_output = frames[127];
        for (command, expected) in [
            (shorten, [0.25, 0.0]),
            (solo(b), [0.0, 0.25]),
            (solo(a), [0.25, 0.0]),
            (solo(a), [0.25, 0.25]),
        ] {
            let previous = editor.project_arc();
            editor.execute(command).unwrap();
            let revision = PreparedRevision::try_prepare_incremental(
                &previous,
                editor.project(),
                &playing.revision,
            )
            .unwrap()
            .unwrap();
            let mut next = SessionPlayback::new(Arc::new(revision)).unwrap();
            let cursor = playing.performance_frame();
            next.preview_stream_handoff_with_scope(&mut playing, 128, None, &mut |_| Ok(()), true)
                .unwrap();
            let report = next.try_inherit_state_live_from(&mut playing).unwrap();
            assert!(!report.running_audio_restart);
            assert_eq!(next.performance_frame(), cursor);
            endpoint.render(&mut next, &mut frames).unwrap();
            // At 48 kHz a newly audible instrument takes 240 frames to fade in.
            for (index, frame) in frames.iter().enumerate() {
                for channel in 0..2 {
                    let level = if previous_output[channel] == 0.0 {
                        expected[channel] * (index + 1) as f32 / 240.0
                    } else {
                        expected[channel]
                    };
                    assert!(
                        (frame[channel] - level).abs() < 1e-6,
                        "session={session} frame={index} channel={channel}"
                    );
                }
            }
            endpoint.render(&mut next, &mut frames).unwrap();
            assert_eq!(frames[127], expected, "session={session}");
            previous_output = expected;
            playing = next;
        }
    }
}

#[test]
fn deleting_a_hosted_track_with_effects_retires_only_its_instrument() {
    let (mut editor, first) = fixture();
    let track = editor.project().tracks()[0].id();
    let (_, second) = add_second_synth(&mut editor);
    for effect in ["hex.utility", "hex.delay"] {
        editor
            .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track,
                before: None,
                state: crate::default_native_device_state(DeviceTypeId::from_static(effect))
                    .unwrap(),
            }))
            .unwrap();
    }
    let before = prepare_instruments(&editor, first, Some(second), true, 1).unwrap();
    let mut playing = SessionPlayback::new(before).unwrap();
    let mut endpoint = MultiEndpoint::default();
    playing.apply(SessionPlaybackCommand::Play).unwrap();
    endpoint.render(&mut playing, &mut [[0.0; 2]; 128]).unwrap();
    assert_eq!(endpoint.notes.len(), 2);

    editor
        .execute(Command::from(hex_project::TrackCommand::RemoveTracks(
            vec![track],
        )))
        .unwrap();
    let after = prepare_instruments(&editor, second, None, true, 1).unwrap();
    let mut next = SessionPlayback::new(after).unwrap();
    next.handoff_policy.require_continuous_insert = true;
    let mut blocks = 0;
    while next.advance_native_removal_from(&mut playing).unwrap() == NativeRemovalProgress::Fading {
        assert!(blocks < 8, "track fade did not finish");
        endpoint.render(&mut playing, &mut [[0.0; 2]; 128]).unwrap();
        blocks += 1;
    }
    let cursor = playing.performance_frame();
    let report = next.try_inherit_state_live_from(&mut playing).unwrap();
    assert!(blocks > 0);
    assert!(!report.running_audio_restart);
    assert!(next.playing());
    assert_eq!(next.performance_frame(), cursor);
    assert_eq!(
        playing
            .retired_foreign_instruments()
            .map(|binding| binding.instance)
            .collect::<Vec<_>>(),
        [first.device_id()]
    );
    endpoint.notes.clear();
    endpoint.render(&mut next, &mut [[0.0; 2]; 128]).unwrap();
    assert!(endpoint.notes.is_empty());
    assert_eq!(next.performance_frame(), cursor + 128);
}

#[test]
fn live_and_paused_vst3_instrument_removal_and_native_replacement_retire_worker_on_multi_track_project()
 {
    // 3-track project: track 0 has target VST3 instrument, track 1 has another
    // VST3 instrument, track 2 has a native effect — exercises generalized
    // `held_removal::candidate` beyond the minimal 2-track zero-effect fixture.
    let (mut editor, first_id) = fixture();
    let track0 = editor.project().tracks()[0].id();
    let inst0 = editor
        .project()
        .track(track0)
        .unwrap()
        .instrument()
        .unwrap()
        .id();
    let (track1, second_id) = add_second_synth(&mut editor);
    let Created::Track(track2) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "fx".into(),
        }))
        .unwrap()
    else {
        panic!("audio track");
    };
    let delay = crate::default_native_device_state(DeviceTypeId::from_static("hex.delay")).unwrap();
    editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track: track2,
            before: None,
            state: delay,
        }))
        .unwrap();

    let before = prepare_instruments(&editor, first_id, Some(second_id), true, 1).unwrap();
    let expected_binding = hex_lattice_contract::ForeignProcessorBinding {
        root: 1,
        instance: inst0.value(),
        graph: 1,
        epoch: 1,
    };

    // Delete the whole first track while both instruments hold notes. The
    // surviving worker changes track index, but must keep its note and clock.
    let mut deleted = Editor::new(editor.project().clone(), 16).unwrap();
    deleted
        .execute(Command::from(hex_project::TrackCommand::RemoveTrack(
            track0,
        )))
        .unwrap();
    let after = prepare_instruments(&deleted, second_id, None, true, 1).unwrap();
    let mut playing = SessionPlayback::new(Arc::clone(&before)).unwrap();
    let mut endpoint = MultiEndpoint::default();
    playing.apply(SessionPlaybackCommand::Play).unwrap();
    endpoint.render(&mut playing, &mut [[0.0; 2]; 128]).unwrap();
    assert_eq!(endpoint.notes.len(), 2);
    let mut next = SessionPlayback::new(after).unwrap();
    next.handoff_policy.require_continuous_insert = true;
    let mut blocks = 0;
    while next.advance_native_removal_from(&mut playing).unwrap() == NativeRemovalProgress::Fading {
        assert!(blocks < 8, "track fade did not finish");
        endpoint.render(&mut playing, &mut [[0.0; 2]; 128]).unwrap();
        blocks += 1;
    }
    let cursor = playing.performance_frame();
    let report = next.try_inherit_state_live_from(&mut playing).unwrap();
    assert!(!report.running_audio_restart);
    assert!(blocks > 0);
    assert!(next.clocks.playing);
    assert_eq!(next.performance_frame(), cursor);
    assert_eq!(
        playing.retired_foreign_instruments().collect::<Vec<_>>(),
        [expected_binding]
    );
    endpoint.notes.clear();
    endpoint.render(&mut next, &mut [[0.0; 2]; 128]).unwrap();
    assert!(endpoint.notes.is_empty());
    assert_eq!(next.performance_frame(), cursor + 128);

    // Removing the last latency-bearing worker changes the output horizon.
    // The existing confirmed transport cut must still be available.
    let mut single = Editor::new(editor.project().clone(), 16).unwrap();
    single
        .execute(Command::from(hex_project::TrackCommand::RemoveTrack(
            track1,
        )))
        .unwrap();
    let mut donor =
        SessionPlayback::new(prepare_instruments(&single, first_id, None, true, 1).unwrap())
            .unwrap();
    donor.apply(SessionPlaybackCommand::Play).unwrap();
    endpoint.render(&mut donor, &mut [[0.0; 2]; 128]).unwrap();
    single
        .execute(Command::from(hex_project::TrackCommand::RemoveTrack(
            track0,
        )))
        .unwrap();
    let remaining = prepare_instruments(&single, first_id, None, true, 1).unwrap();
    let mut offer = SessionPlayback::new(Arc::clone(&remaining)).unwrap();
    offer.handoff_policy.require_continuous_insert = true;
    assert!(donor.main_output_latency_frames() > offer.main_output_latency_frames());
    assert!(matches!(
        offer.try_inherit_state_live_from(&mut donor),
        Err(SessionPlaybackError::DeviceInsertNeedsConfirmation)
    ));
    donor.set_playing_at_device_insert_cut(false);
    SessionPlayback::new(remaining)
        .unwrap()
        .try_inherit_state_at_device_insert_cut(&mut donor)
        .unwrap();
    assert_eq!(
        donor.retired_foreign_instruments().next(),
        Some(expected_binding)
    );

    // Candidate A: Remove target VST3 instrument.
    let mut removed_editor = Editor::new(editor.project().clone(), 16).unwrap();
    removed_editor
        .execute(Command::from(
            hex_project::DeviceCommand::RemoveInstrument { track: track0 },
        ))
        .unwrap();
    let removed_rev = prepare_instruments(&removed_editor, second_id, None, true, 1).unwrap();

    // A fenced bounce removes the baked worker while another VST3 track
    // keeps its running note and worker clock at the same cursor.
    let mut previous = SessionPlayback::new(Arc::clone(&before)).unwrap();
    let mut endpoint = MultiEndpoint::default();
    previous.apply(SessionPlaybackCommand::Play).unwrap();
    endpoint.render(&mut previous, &mut [[0.0; 2]; 32]).unwrap();
    let cursor = previous.clocks.arrangement_frame;
    let retained_onset = endpoint
        .notes
        .iter()
        .find(|(device, _, note)| {
            *device == second_id.device_id()
                && note.kind == hex_lattice::foreign::ForeignNoteKind::On
        })
        .unwrap()
        .2;
    endpoint.notes.clear();
    let mut baked = SessionPlayback::new(Arc::clone(&removed_rev)).unwrap();
    baked.request_live_restart();
    let report = baked.inherit_state_fenced_restart(&mut previous).unwrap();
    assert!(report.running_audio_restart);
    assert_eq!(baked.clocks.arrangement_frame, cursor);
    assert!(baked.clocks.playing);
    assert_eq!(
        previous.retired_foreign_instruments().collect::<Vec<_>>(),
        [expected_binding]
    );
    assert_eq!(baked.retired_foreign_instruments().next(), None);
    endpoint
        .render(&mut baked, &mut vec![[0.0; 2]; 24_500])
        .unwrap();
    assert!(endpoint.notes.iter().any(|(device, _, note)| {
        *device == second_id.device_id()
            && note.kind == hex_lattice::foreign::ForeignNoteKind::Off
            && note.note_id == retained_onset.note_id
    }));
    assert!(endpoint.notes.iter().all(|(device, _, note)| {
        *device == second_id.device_id() && note.kind != hex_lattice::foreign::ForeignNoteKind::On
    }));

    // Candidate B: Replace target VST3 instrument with native sine.
    let mut replaced_editor = Editor::new(editor.project().clone(), 16).unwrap();
    let sine = crate::default_native_device_state_for_class(
        crate::NativeDeviceClass::Instrument,
        hex_project::TEST_INSTRUMENT_TYPE_ID,
    )
    .unwrap();
    replaced_editor
        .execute(Command::from(
            hex_project::DeviceCommand::ReplaceTrackInstrument {
                track: track0,
                replacing: inst0,
                state: sine,
            },
        ))
        .unwrap();
    let replaced_rev = prepare_instruments(&replaced_editor, second_id, None, true, 1).unwrap();

    // Subcase 1 & 2: Playing with held notes AND playing between notes, for
    // both removal and native replacement.
    for (label, after) in [("remove", &removed_rev), ("replace-native", &replaced_rev)] {
        for advance_frames in [32_usize, 24_500_usize] {
            let mut playing = SessionPlayback::new(Arc::clone(&before)).unwrap();
            let mut endpoint = MultiEndpoint::default();
            playing.apply(SessionPlaybackCommand::Play).unwrap();
            endpoint
                .render(&mut playing, &mut vec![[0.0; 2]; advance_frames])
                .unwrap();

            let mut offer = SessionPlayback::new(Arc::clone(after)).unwrap();
            offer.handoff_policy.require_continuous_insert = true;
            assert!(
                matches!(
                    offer.try_inherit_state_live_from(&mut playing),
                    Err(SessionPlaybackError::DeviceInsertNeedsConfirmation)
                ),
                "{label} at frame {advance_frames}: playing must offer confirmation cut"
            );

            playing.set_playing_at_device_insert_cut(false);
            let mut confirmed = SessionPlayback::new(Arc::clone(after)).unwrap();
            confirmed
                .try_inherit_state_at_device_insert_cut(&mut playing)
                .unwrap_or_else(|e| {
                    panic!("{label} at frame {advance_frames}: confirmed cut failed: {e:?}")
                });
            let expected_retired = (advance_frames == 32).then_some(expected_binding);
            assert_eq!(
                playing.retired_foreign_instruments().next(),
                expected_retired,
                "{label} at frame {advance_frames}: retiring donor must record displaced binding only when notes are held"
            );
        }
    }

    // Subcase 3: Paused with held notes — fenced edit succeeds and records the
    // displaced binding; unfenced inherit still refuses.
    let mut paused = SessionPlayback::new(Arc::clone(&before)).unwrap();
    let mut endpoint = MultiEndpoint::default();
    paused.apply(SessionPlaybackCommand::Play).unwrap();
    endpoint.render(&mut paused, &mut [[0.0; 2]; 32]).unwrap();
    paused.apply(SessionPlaybackCommand::Pause).unwrap();

    let mut unfenced = SessionPlayback::new(Arc::clone(&removed_rev)).unwrap();
    assert!(matches!(
        unfenced.try_inherit_state_live_from(&mut paused),
        Err(super::super::foreign_arrangement::INCOMPATIBLE_HANDOFF)
    ));

    let mut fenced = SessionPlayback::new(removed_rev).unwrap();
    fenced.handoff_policy.require_continuous_insert = true;
    fenced
        .try_inherit_state_live_from(&mut paused)
        .expect("paused fenced VST3 instrument removal must succeed");
    assert_eq!(
        paused.retired_foreign_instruments().next(),
        Some(expected_binding)
    );
}

#[test]
fn upstream_effect_insert_before_vst3_effect_with_vst3_instrument_succeeds_playing_and_paused() {
    // Track 0 has a VST3 instrument AND a downstream VST3 effect. Inserting a
    // zero-latency native effect between them re-prepares the downstream VST3
    // effect on a fresh worker epoch (upstream chain topology changed).
    let (mut editor, inst_id) = fixture();
    let track = editor.project().tracks()[0].id();
    let Created::Device(vst_fx) = editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: NativeDeviceState::new(VST3, 1, vec![19]).unwrap(),
        }))
        .unwrap()
    else {
        panic!("vst3 effect");
    };
    let fx_id =
        ProcessorInstanceIdentity::new(ProcessorChainOwner::Track(track.value()), vst_fx.value())
            .unwrap();

    let prepare_pair = |editor: &Editor, fx_epoch: u64, fx_latency: u32| {
        struct SplitDef {
            inst: ProcessorInstanceIdentity,
            fx: ProcessorInstanceIdentity,
            fx_epoch: u64,
            fx_latency: u32,
        }
        impl NativeDeviceMetadata for SplitDef {
            fn type_id(&self) -> DeviceTypeId {
                VST3
            }
            fn state_version(&self) -> u32 {
                1
            }
            fn descriptors(&self) -> &'static [ParameterDescriptor] {
                &[]
            }
            fn default_state(&self) -> Result<NativeDeviceState, DeviceContractError> {
                NativeDeviceState::new(VST3, 1, vec![19])
            }
            fn migrate_state(
                &self,
                state: &NativeDeviceState,
            ) -> Result<NativeDeviceState, DeviceContractError> {
                if state != &self.default_state()? {
                    return Err(DeviceContractError::MalformedState);
                }
                Ok(state.clone())
            }
            fn read_parameter(
                &self,
                _: &NativeDeviceState,
                _: ParameterId,
            ) -> Result<ParameterValue, DeviceContractError> {
                Err(DeviceContractError::UnknownParameter)
            }
            fn patch_parameter(
                &self,
                _: &NativeDeviceState,
                _: ParameterId,
                _: ParameterValue,
            ) -> Result<NativeDeviceState, DeviceContractError> {
                Err(DeviceContractError::UnknownParameter)
            }
        }
        impl NativeDeviceDefinition for SplitDef {
            fn prepare_matrix(
                &self,
                state: &NativeDeviceState,
            ) -> Result<StereoMatrix, DeviceContractError> {
                self.migrate_state(state)?;
                Ok(StereoMatrix::identity())
            }
            fn prepare_instance_runtime_factory(
                &self,
                identity: ProcessorInstanceIdentity,
                state: &NativeDeviceState,
                _: &DevicePreparationContext<'_>,
            ) -> Result<Option<PreparedProcessorFactory>, DeviceContractError> {
                self.migrate_state(state)?;
                let (epoch, latency, is_inst) = if identity == self.inst {
                    (1, 0, true)
                } else if identity == self.fx {
                    (self.fx_epoch, self.fx_latency, false)
                } else {
                    return Err(DeviceContractError::InvalidId);
                };
                let facts = PreparedForeignProcessor::new(256, latency, 512)?.with_binding(
                    hex_lattice_contract::ForeignProcessorBinding {
                        root: 1,
                        instance: identity.device_id(),
                        graph: 1,
                        epoch,
                    },
                )?;
                let facts = if is_inst {
                    facts.with_instrument_profile()
                } else {
                    facts
                };
                Ok(Some(PreparedProcessorFactory::Foreign(facts)))
            }
        }
        let def = SplitDef {
            inst: inst_id,
            fx: fx_id,
            fx_epoch,
            fx_latency,
        };
        let defs: [&dyn NativeDeviceDefinition; 2] = [&def, &hex_devices::eq::EqDefinition];
        let registry = NativeDeviceRegistry::new(&defs).unwrap();
        Arc::new(
            PreparedRevision::prepare_with_effect_registry(
                editor.project(),
                &std::collections::BTreeMap::new(),
                Arc::new(SineTable::new()),
                None,
                &registry,
            )
            .unwrap(),
        )
    };

    let mut after_editor = Editor::new(editor.project().clone(), 16).unwrap();
    let eq = crate::default_native_device_state(DeviceTypeId::from_static("hex.eq")).unwrap();
    after_editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: Some(vst_fx),
            state: eq,
        }))
        .unwrap();

    // Subcase 1: Zero-latency VST3 effect (non-relocating confirmed cut while playing).
    let before_zero = prepare_pair(&editor, 1, 0);
    let after_zero = prepare_pair(&after_editor, 2, 0);
    let mut playing = SessionPlayback::new(before_zero).unwrap();
    let mut endpoint = MultiEndpoint::default();
    playing.apply(SessionPlaybackCommand::Play).unwrap();
    endpoint.render(&mut playing, &mut [[0.0; 2]; 32]).unwrap();
    assert_eq!(endpoint.notes.len(), 1);

    let mut offer = SessionPlayback::new(Arc::clone(&after_zero)).unwrap();
    offer.handoff_policy.require_continuous_insert = true;
    assert!(matches!(
        offer.try_inherit_state_live_from(&mut playing),
        Err(SessionPlaybackError::DeviceInsertNeedsConfirmation)
    ));
    playing.set_playing_at_device_insert_cut(false);
    let mut confirmed = SessionPlayback::new(after_zero).unwrap();
    confirmed
        .try_inherit_state_at_device_insert_cut(&mut playing)
        .expect("confirmed cut with fresh downstream VST3 effect binding must succeed");
    assert_eq!(confirmed.arrangement_frame(), 32);
    confirmed.set_playing_at_device_insert_cut(true);
    endpoint.notes.clear();
    endpoint
        .render(&mut confirmed, &mut vec![[0.0; 2]; 24_000])
        .unwrap();
    assert!(
        endpoint.notes.iter().any(|note| note.2.kind == Off),
        "surviving VST3 instrument gate must emit its note-off after confirmed cut"
    );

    // Subcase 2: Latency-bearing VST3 effect (relocating paused fenced edit).
    let before_lat = prepare_pair(&editor, 1, 64);
    let after_lat = prepare_pair(&after_editor, 2, 64);
    let mut paused = SessionPlayback::new(before_lat).unwrap();
    let mut endpoint = MultiEndpoint::default();
    paused.apply(SessionPlaybackCommand::Play).unwrap();
    endpoint.render(&mut paused, &mut [[0.0; 2]; 32]).unwrap();
    paused.apply(SessionPlaybackCommand::Pause).unwrap();

    let mut fenced = SessionPlayback::new(after_lat).unwrap();
    fenced.handoff_policy.require_continuous_insert = true;
    fenced
        .try_inherit_state_live_from(&mut paused)
        .expect("paused fenced upstream effect insert must preserve VST3 instrument gate");
    assert_eq!(fenced.arrangement_frame(), 32);
    assert!(!fenced.playing());
    fenced.apply(SessionPlaybackCommand::Play).unwrap();
    endpoint.notes.clear();
    endpoint
        .render(&mut fenced, &mut vec![[0.0; 2]; 24_000])
        .unwrap();
    assert!(
        endpoint.notes.iter().any(|note| note.2.kind == Off),
        "preserved VST3 instrument gate must emit its note-off after paused edit resumes"
    );
}

#[test]
fn live_and_paused_vst3_instrument_remove_and_undo_with_active_downstream_vst3_effects() {
    use hex_lattice::{DevicePreparationContext, foreign::PreparedForeignProcessor};
    use hex_project::{Command, Created, Project};

    let (mut editor, inst_id) = fixture();
    let track = editor.project().tracks()[0].id();
    let Created::Device(room_fx) = editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: NativeDeviceState::new(VST3, 1, vec![19]).unwrap(),
        }))
        .unwrap()
    else {
        panic!("vst3 room");
    };
    let Created::Device(delay_fx) = editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: NativeDeviceState::new(VST3, 1, vec![19]).unwrap(),
        }))
        .unwrap()
    else {
        panic!("vst3 delay");
    };

    let owner = ProcessorChainOwner::Track(track.value());
    let room_id = ProcessorInstanceIdentity::new(owner, room_fx.value()).unwrap();
    let delay_id = ProcessorInstanceIdentity::new(owner, delay_fx.value()).unwrap();

    let prepare_chain = |project: &Project, inst_epoch: u64, fx_epoch: u64| {
        struct ChainDef {
            inst: ProcessorInstanceIdentity,
            room: ProcessorInstanceIdentity,
            delay: ProcessorInstanceIdentity,
            inst_epoch: u64,
            fx_epoch: u64,
        }
        impl NativeDeviceMetadata for ChainDef {
            fn type_id(&self) -> DeviceTypeId {
                VST3
            }
            fn state_version(&self) -> u32 {
                1
            }
            fn descriptors(&self) -> &'static [ParameterDescriptor] {
                &[]
            }
            fn default_state(&self) -> Result<NativeDeviceState, DeviceContractError> {
                NativeDeviceState::new(VST3, 1, vec![19])
            }
            fn migrate_state(
                &self,
                state: &NativeDeviceState,
            ) -> Result<NativeDeviceState, DeviceContractError> {
                if state != &self.default_state()? {
                    return Err(DeviceContractError::MalformedState);
                }
                Ok(state.clone())
            }
            fn read_parameter(
                &self,
                _: &NativeDeviceState,
                _: ParameterId,
            ) -> Result<ParameterValue, DeviceContractError> {
                Err(DeviceContractError::UnknownParameter)
            }
            fn patch_parameter(
                &self,
                _: &NativeDeviceState,
                _: ParameterId,
                _: ParameterValue,
            ) -> Result<NativeDeviceState, DeviceContractError> {
                Err(DeviceContractError::UnknownParameter)
            }
        }
        impl NativeDeviceDefinition for ChainDef {
            fn prepare_matrix(
                &self,
                state: &NativeDeviceState,
            ) -> Result<StereoMatrix, DeviceContractError> {
                self.migrate_state(state)?;
                Ok(StereoMatrix::identity())
            }
            fn prepare_instance_runtime_factory(
                &self,
                identity: ProcessorInstanceIdentity,
                state: &NativeDeviceState,
                _: &DevicePreparationContext<'_>,
            ) -> Result<Option<PreparedProcessorFactory>, DeviceContractError> {
                self.migrate_state(state)?;
                let (epoch, latency, is_inst) = if identity == self.inst {
                    (self.inst_epoch, 0, true)
                } else if identity == self.room {
                    (self.fx_epoch, 0, false)
                } else if identity == self.delay {
                    (self.fx_epoch, 64, false)
                } else {
                    return Err(DeviceContractError::InvalidId);
                };
                let facts = PreparedForeignProcessor::new(256, latency, 512)?.with_binding(
                    hex_lattice_contract::ForeignProcessorBinding {
                        root: 1,
                        instance: identity.device_id(),
                        graph: 1,
                        epoch,
                    },
                )?;
                let facts = if is_inst {
                    facts.with_instrument_profile()
                } else {
                    facts
                };
                Ok(Some(PreparedProcessorFactory::Foreign(facts)))
            }
        }
        let def = ChainDef {
            inst: inst_id,
            room: room_id,
            delay: delay_id,
            inst_epoch,
            fx_epoch,
        };
        let defs: [&dyn NativeDeviceDefinition; 1] = [&def];
        let registry = NativeDeviceRegistry::new(&defs).unwrap();
        Arc::new(
            PreparedRevision::prepare_with_effect_registry(
                project,
                &std::collections::BTreeMap::new(),
                Arc::new(SineTable::new()),
                None,
                &registry,
            )
            .unwrap(),
        )
    };

    let with_inst = editor.project().clone();
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::RemoveInstrument { track },
        ))
        .unwrap();
    let without_inst = editor.project().clone();

    let rev_initial = prepare_chain(&with_inst, 1, 1);
    let rev_removed = prepare_chain(&without_inst, 1, 2);
    let rev_undone = prepare_chain(&with_inst, 2, 3);

    // Removing the entire chain changes the latency horizon. The live offer
    // must keep its worker until the user accepts the transport cut.
    let mut deleted = Editor::new(with_inst.clone(), 16).unwrap();
    deleted
        .execute(Command::from(hex_project::TrackCommand::RemoveTracks(
            vec![track],
        )))
        .unwrap();
    let after_delete = prepare_chain(deleted.project(), 1, 1);
    let mut donor = SessionPlayback::new(Arc::clone(&rev_initial)).unwrap();
    let mut endpoint = MultiEndpoint::default();
    donor.apply(SessionPlaybackCommand::Play).unwrap();
    endpoint.render(&mut donor, &mut [[0.0; 2]; 32]).unwrap();
    let mut offer = SessionPlayback::new(Arc::clone(&after_delete)).unwrap();
    offer.handoff_policy.require_continuous_insert = true;
    assert!(matches!(
        offer.try_inherit_state_live_from(&mut donor),
        Err(SessionPlaybackError::DeviceInsertNeedsConfirmation)
    ));
    assert!(donor.playing());
    assert_eq!(donor.retired_foreign_instruments().count(), 0);
    donor.set_playing_at_device_insert_cut(false);
    SessionPlayback::new(after_delete)
        .unwrap()
        .try_inherit_state_at_device_insert_cut(&mut donor)
        .unwrap();
    assert_eq!(
        donor.retired_foreign_instruments().next().unwrap().instance,
        inst_id.device_id()
    );

    // 1. Live playing: remove VST3 instrument -> confirmed cut -> undo re-attach -> confirmed cut.
    let mut playing = SessionPlayback::new(Arc::clone(&rev_initial)).unwrap();
    let mut endpoint = MultiEndpoint::default();
    playing.apply(SessionPlaybackCommand::Play).unwrap();
    endpoint.render(&mut playing, &mut [[0.0; 2]; 32]).unwrap();
    assert_eq!(endpoint.notes.len(), 1);

    let mut remove_offer = SessionPlayback::new(Arc::clone(&rev_removed)).unwrap();
    remove_offer.handoff_policy.require_continuous_insert = true;
    assert!(matches!(
        remove_offer.try_inherit_state_live_from(&mut playing),
        Err(SessionPlaybackError::DeviceInsertNeedsConfirmation)
    ));
    playing.set_playing_at_device_insert_cut(false);
    let mut removed = SessionPlayback::new(Arc::clone(&rev_removed)).unwrap();
    removed
        .try_inherit_state_at_device_insert_cut(&mut playing)
        .expect("live confirmed cut removing VST3 instrument must succeed");
    removed.set_playing_at_device_insert_cut(true);
    endpoint.render(&mut removed, &mut [[0.0; 2]; 32]).unwrap();

    let mut undo_offer = SessionPlayback::new(Arc::clone(&rev_undone)).unwrap();
    undo_offer.handoff_policy.require_continuous_insert = true;
    assert!(matches!(
        undo_offer.try_inherit_state_live_from(&mut removed),
        Err(SessionPlaybackError::DeviceInsertNeedsConfirmation)
    ));
    removed.set_playing_at_device_insert_cut(false);
    let mut restored = SessionPlayback::new(Arc::clone(&rev_undone)).unwrap();
    restored
        .try_inherit_state_at_device_insert_cut(&mut removed)
        .expect("live confirmed cut undoing VST3 instrument removal with downstream VST3 effects must succeed");
    assert_eq!(restored.arrangement_frame(), 64);
    restored.set_playing_at_device_insert_cut(true);
    endpoint.render(&mut restored, &mut [[0.0; 2]; 32]).unwrap();

    // 2. Paused: undo re-attach with fenced continuous-insert flag succeeds immediately.
    let mut paused = SessionPlayback::new(Arc::clone(&rev_removed)).unwrap();
    paused.apply(SessionPlaybackCommand::Play).unwrap();
    endpoint.render(&mut paused, &mut [[0.0; 2]; 32]).unwrap();
    paused.apply(SessionPlaybackCommand::Pause).unwrap();
    let mut paused_restored = SessionPlayback::new(rev_undone).unwrap();
    paused_restored.handoff_policy.require_continuous_insert = true;
    paused_restored
        .try_inherit_state_live_from(&mut paused)
        .expect("paused fenced undo of VST3 instrument removal must succeed");
    assert_eq!(paused_restored.arrangement_frame(), 32);
    assert!(!paused_restored.playing());
}

#[test]
fn hosted_session_pass_keeps_one_held_note_across_arrangement_wraps() {
    use crate::live_keyboard_runtime::{
        ComputerKeyboardInput, KeyboardActivationClock, LiveNoteEvent,
    };
    use crate::midi_capture::{MidiCaptureBinding, MidiCaptureEvent, MidiCaptureRoute};

    let (mut editor, identity, clip) = session_held_note_project();
    editor
        .execute(Command::from(hex_project::TrackCommand::SetLoopRegion {
            start: 0,
            end: 96,
            enabled: true,
        }))
        .unwrap();
    let track = &editor.project().tracks()[0];
    let mut playback = SessionPlayback::new(prepare(&editor, identity, true).unwrap()).unwrap();
    let clock = Arc::new(KeyboardActivationClock::default());
    let input = Arc::new(
        ComputerKeyboardInput::with_output_activation(Arc::clone(&clock))
            .unwrap()
            .with_live_notes()
            .unwrap()
            .with_recording_support()
            .unwrap(),
    );
    playback
        .prepare_foreign_keyboard(track.id(), Arc::clone(&input))
        .unwrap();
    playback
        .apply(SessionPlaybackCommand::LaunchClip {
            clip,
            quantization: crate::LaunchQuantization::Immediate,
        })
        .unwrap();
    playback.apply(SessionPlaybackCommand::Play).unwrap();
    let mut endpoint = MultiEndpoint::default();
    endpoint.render(&mut playback, &mut [[0.0; 2]; 64]).unwrap();
    let route = playback.route_status(0).unwrap();
    let hardware = input.begin_live_notes_activation_on_control().unwrap();
    let notes = input.live_notes().unwrap();
    let binding = MidiCaptureBinding {
        take_id: 1,
        track: track.id(),
        device: track.instrument().unwrap().id(),
        sample_rate: 48_000,
        output_epoch: input.output_epoch_on_control().unwrap(),
        keys: input.begin_ordered_keys_on_control().unwrap(),
        hardware: Some(hardware),
        first_frame: 0,
        end_frame: 750,
        loop_region: None,
        route: MidiCaptureRoute::SessionMidi {
            clip,
            origin: route.active_origin.unwrap(),
            clock_anchor: playback.clock_anchor(),
        },
    };
    playback.arm_midi_capture(binding, &clock).unwrap();
    let mut occurrence = None;
    for frame in [64, 128, 192, 256] {
        if frame == 64 {
            notes
                .publish(
                    hardware,
                    LiveNoteEvent::NoteOn {
                        channel: 2,
                        pitch: 72,
                        velocity: 100,
                    },
                )
                .unwrap();
        }
        if frame == 256 {
            notes
                .publish(
                    hardware,
                    LiveNoteEvent::NoteOff {
                        channel: 2,
                        pitch: 72,
                        velocity: 0,
                    },
                )
                .unwrap();
        }
        playback.begin_midi_capture_quantum();
        endpoint.render(&mut playback, &mut [[0.0; 2]; 64]).unwrap();
        let render = playback.midi_capture_render(1).unwrap().unwrap();
        assert_eq!(
            (
                render.clock.content_frame,
                render.clock.performance_frame,
                render.clock.loop_pass
            ),
            (frame, frame, 0)
        );
        match frame {
            64 => {
                assert_eq!(render.events.len(), 1);
                assert!(matches!(
                    render.events[0].event,
                    MidiCaptureEvent::On { pitch: 72, .. }
                ));
                occurrence = Some(render.events[0].occurrence_id);
            }
            256 => {
                assert_eq!(render.events.len(), 1);
                assert_eq!(render.events[0].event, MidiCaptureEvent::Off);
                assert_eq!(Some(render.events[0].occurrence_id), occurrence);
            }
            _ => assert!(render.events.is_empty()),
        }
    }
}

#[test]
fn vst3_instrument_records_hardware_and_computer_keyboard_midi_excluding_pre_arm_notes() {
    use crate::live_keyboard_runtime::{
        ComputerKeyboardInput, KeyboardActivationClock, LiveNoteEvent,
    };
    use crate::midi_capture::{
        MidiCaptureBinding, MidiCaptureEvent, MidiCaptureRoute, MidiCaptureSource,
        OPEN_ENDED_CAPTURE_END_FRAME,
    };

    let (editor, identity) = fixture();
    let track = editor.project().tracks()[0].id();
    let device = editor
        .project()
        .track(track)
        .unwrap()
        .instrument()
        .unwrap()
        .id();
    let revision = prepare(&editor, identity, true).unwrap();
    let mut playback = SessionPlayback::new(revision).unwrap();
    let clock = Arc::new(KeyboardActivationClock::default());
    let input = Arc::new(
        ComputerKeyboardInput::with_output_activation(Arc::clone(&clock))
            .unwrap()
            .with_live_notes()
            .unwrap()
            .with_recording_support()
            .unwrap(),
    );
    playback
        .prepare_foreign_keyboard(track, Arc::clone(&input))
        .expect("vst3 keyboard with recording support must prepare cleanly");
    let output_epoch = input.output_epoch_on_control().unwrap();
    let live_queue = input.live_notes().unwrap();
    let hw_token = input.begin_live_notes_activation_on_control().unwrap();

    let mut endpoint = MultiEndpoint::default();
    playback.apply(SessionPlaybackCommand::Play).unwrap();

    // Play a pre-Arm note that stays held across Arm — its release must reach
    // the VST3 plugin without inventing a recorded onset or release event.
    live_queue
        .publish(
            hw_token,
            LiveNoteEvent::NoteOn {
                channel: 0,
                pitch: 48,
                velocity: 80,
            },
        )
        .unwrap();
    let mut out = [[0.0; 2]; 16];
    endpoint.render(&mut playback, &mut out).unwrap();

    // Arm MIDI capture on the VST3 instrument track.
    let keys_token = input.begin_ordered_keys_on_control().unwrap();
    let binding = MidiCaptureBinding {
        take_id: 1,
        track,
        device,
        sample_rate: 48_000,
        output_epoch,
        keys: keys_token,
        hardware: Some(hw_token),
        first_frame: 0,
        end_frame: OPEN_ENDED_CAPTURE_END_FRAME,
        loop_region: None,
        route: MidiCaptureRoute::Arrangement,
    };
    playback.arm_midi_capture(binding, &clock).unwrap();
    assert!(playback.midi_capture_active());

    // Release pre-Arm pitch 48, play hardware pitch 64 + sustain + expression + release,
    // and play a QWERTY key press + release.
    live_queue
        .publish(
            hw_token,
            LiveNoteEvent::NoteOff {
                channel: 0,
                pitch: 48,
                velocity: 0,
            },
        )
        .unwrap();
    live_queue
        .publish(
            hw_token,
            LiveNoteEvent::NoteOn {
                channel: 1,
                pitch: 64,
                velocity: 110,
            },
        )
        .unwrap();
    live_queue
        .publish(
            hw_token,
            LiveNoteEvent::NotePitchBend {
                channel: 1,
                pitch: 64,
                cents: 200,
            },
        )
        .unwrap();
    live_queue
        .publish(
            hw_token,
            LiveNoteEvent::NoteOff {
                channel: 1,
                pitch: 64,
                velocity: 0,
            },
        )
        .unwrap();
    input.set_key(0, Some((72, 100, 1))).unwrap();
    input.set_key(0, None).unwrap();

    endpoint.render(&mut playback, &mut out).unwrap();
    let render = playback
        .midi_capture_render(1)
        .unwrap()
        .expect("committed VST3 render must expose captured MIDI events");
    let events = render.events;
    // Pre-Arm pitch 48 release must NOT appear in captured events.
    assert!(
        events
            .iter()
            .all(|e| !matches!(e.event, MidiCaptureEvent::On { pitch: 48, .. }))
    );
    let hw_on = events
        .iter()
        .find(|e| {
            e.source
                == MidiCaptureSource::Hardware {
                    activation: hw_token,
                    channel: 1,
                }
                && e.event
                    == MidiCaptureEvent::On {
                        pitch: 64,
                        velocity: 110,
                    }
        })
        .expect("hardware NoteOn must be captured");
    assert!(events.iter().any(|e| {
        e.occurrence_id == hw_on.occurrence_id
            && e.event == MidiCaptureEvent::PitchBend { cents: 200 }
    }));
    assert!(
        events.iter().any(|e| {
            e.occurrence_id == hw_on.occurrence_id && e.event == MidiCaptureEvent::Off
        })
    );
    let key_on = events
        .iter()
        .find(|e| {
            matches!(
                e.source,
                MidiCaptureSource::Computer {
                    activation,
                    key: 0,
                    ..
                } if activation == keys_token
            ) && e.event
                == MidiCaptureEvent::On {
                    pitch: 72,
                    velocity: 100,
                }
        })
        .expect("ordered computer-keyboard NoteOn must be captured");
    assert!(
        events.iter().any(|e| {
            e.occurrence_id == key_on.occurrence_id && e.event == MidiCaptureEvent::Off
        })
    );
    assert_eq!(playback.midi_capture_fault(1), None);
    playback.finish_midi_capture(1).unwrap();
    assert!(!playback.midi_capture_active());
}

#[test]
fn vst3_capture_finish_fault_reports_input_change_before_next_render() {
    use crate::live_keyboard_runtime::{ComputerKeyboardInput, KeyboardActivationClock};
    use crate::midi_capture::{
        MidiCaptureBinding, MidiCaptureFault, MidiCaptureRoute, OPEN_ENDED_CAPTURE_END_FRAME,
    };

    let (editor, identity) = fixture();
    let track = editor.project().tracks()[0].id();
    let device = editor
        .project()
        .track(track)
        .unwrap()
        .instrument()
        .unwrap()
        .id();
    let revision = prepare(&editor, identity, true).unwrap();
    let mut playback = SessionPlayback::new(revision).unwrap();
    let clock = Arc::new(KeyboardActivationClock::default());
    let input = Arc::new(
        ComputerKeyboardInput::with_output_activation(Arc::clone(&clock))
            .unwrap()
            .with_live_notes()
            .unwrap()
            .with_recording_support()
            .unwrap(),
    );
    playback
        .prepare_foreign_keyboard(track, Arc::clone(&input))
        .unwrap();
    let output_epoch = input.output_epoch_on_control().unwrap();
    let hw_token = input.begin_live_notes_activation_on_control().unwrap();
    let keys_token = input.begin_ordered_keys_on_control().unwrap();

    playback.apply(SessionPlaybackCommand::Play).unwrap();
    let binding = MidiCaptureBinding {
        take_id: 1,
        track,
        device,
        sample_rate: 48_000,
        output_epoch,
        keys: keys_token,
        hardware: Some(hw_token),
        first_frame: 0,
        end_frame: OPEN_ENDED_CAPTURE_END_FRAME,
        loop_region: None,
        route: MidiCaptureRoute::Arrangement,
    };
    playback.arm_midi_capture(binding, &clock).unwrap();
    assert_eq!(playback.midi_capture_finish_fault(1), None);

    // Invalidating the live hardware activation before the next render must be
    // visible immediately through `midi_capture_finish_fault`.
    let _next_hw = input.begin_live_notes_activation_on_control().unwrap();
    assert_eq!(
        playback.midi_capture_finish_fault(1),
        Some(MidiCaptureFault::InputChanged)
    );
}

#[test]
fn foreign_arrangement_clock_restart_handoff_preserves_and_releases_held_hardware_notes() {
    use crate::live_keyboard_runtime::{
        ComputerKeyboardInput, KeyboardActivationClock, LiveNoteEvent,
    };

    let (editor, identity) = fixture();
    let track = editor.project().tracks()[0].id();
    let revision = prepare(&editor, identity, true).unwrap();
    let mut old = SessionPlayback::new(Arc::clone(&revision)).unwrap();
    let clock = Arc::new(KeyboardActivationClock::default());
    let input = Arc::new(
        ComputerKeyboardInput::with_output_activation(Arc::clone(&clock))
            .unwrap()
            .with_live_notes()
            .unwrap(),
    );
    old.prepare_foreign_keyboard(track, Arc::clone(&input))
        .unwrap();
    let live_queue = input.live_notes().unwrap();
    let hw_token = input.begin_live_notes_activation_on_control().unwrap();

    let mut endpoint = NoteEndpoint::default();
    live_queue
        .publish(
            hw_token,
            LiveNoteEvent::NoteOn {
                channel: 0,
                pitch: 64,
                velocity: 100,
            },
        )
        .unwrap();
    let mut out = [[0.0; 2]; 32];
    endpoint.render(&mut old, &mut out).unwrap();
    assert!(
        endpoint.notes.iter().any(|&(_, note)| note.kind
            == hex_lattice::foreign::ForeignNoteKind::On
            && note.pitch == 64),
        "held hardware note must sound before handoff"
    );

    // Perform a paused (`!keep_clock`) handoff with a different keyboard so
    // the retained worker must still know about the held hardware gate and
    // release it cleanly instead of sticking forever.
    let mut next = SessionPlayback::new(revision).unwrap();
    let other_input = Arc::new(
        ComputerKeyboardInput::with_output_activation(clock)
            .unwrap()
            .with_live_notes()
            .unwrap(),
    );
    next.prepare_foreign_keyboard(track, other_input).unwrap();
    next.try_inherit_state_live_from(&mut old).unwrap();

    endpoint.notes.clear();
    endpoint.render(&mut next, &mut out).unwrap();
    assert!(
        endpoint.notes.iter().any(|&(_, note)| note.kind
            == hex_lattice::foreign::ForeignNoteKind::Off
            && note.pitch == 64),
        "clock-restart handoff must preserve held hardware notes and release them on keyboard change"
    );
}

#[test]
fn foreign_instrument_block_render_batches_authored_notes_and_matches_scalar() {
    let (mut editor, identity) = fixture();
    let clip = editor.project().tracks()[0].midi_clips()[0].id();
    // Add an intra-block note-on/off pair and a CC event inside a short 64-frame loop.
    let start = editor.project().tempo_map().frame_to_beat(2).unwrap();
    let end = editor.project().tempo_map().frame_to_beat(6).unwrap();
    let cc_beat = editor.project().tempo_map().frame_to_beat(4).unwrap();
    let duration = BeatTime::from_raw(end.raw() - start.raw());
    editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
            clip,
            start,
            duration,
            pitch: 67,
            channel: 0,
            velocity: 110,
        }))
        .unwrap();
    editor
        .execute(Command::from(
            hex_project::MidiCommand::SetMidiExpressionLane {
                clip,
                kind: hex_project::MidiLaneKind::ControlChange(74),
                points: vec![hex_project::MidiLanePoint {
                    beat: cc_beat,
                    channel: 0,
                    value: 96,
                }],
            },
        ))
        .unwrap();
    editor
        .execute(Command::from(hex_project::TrackCommand::SetLoopRegion {
            start: 0,
            end: 64,
            enabled: true,
        }))
        .unwrap();
    let revision = prepare(&editor, identity, true).unwrap();

    let mut block_rt = SessionPlayback::new(Arc::clone(&revision)).unwrap();
    let mut scalar_rt = SessionPlayback::new(revision).unwrap();
    let mut block_ep = NoteEndpoint {
        instrument_sample: 0.25,
        ..NoteEndpoint::default()
    };
    let mut scalar_ep = NoteEndpoint {
        instrument_sample: 0.25,
        ..NoteEndpoint::default()
    };

    block_rt.apply(SessionPlaybackCommand::Play).unwrap();
    scalar_rt.apply(SessionPlaybackCommand::Play).unwrap();

    const QUANTUM: usize = 8;
    for cb in 0..16 {
        if cb == 11 {
            block_rt.apply(SessionPlaybackCommand::Pause).unwrap();
            scalar_rt.apply(SessionPlaybackCommand::Pause).unwrap();
        }
        let mut block_out = [[0.0_f32; 2]; QUANTUM];
        block_ep.render(&mut block_rt, &mut block_out).unwrap();
        assert_eq!(
            block_ep.segments, 1,
            "cb={cb}: expected 1 batched foreign instrument segment per 8-frame block, got {}",
            block_ep.segments
        );

        let mut scalar_out = [[0.0_f32; 2]; QUANTUM];
        let mut scalar_notes = Vec::new();
        for (i, sample) in scalar_out.iter_mut().enumerate() {
            scalar_ep
                .render(&mut scalar_rt, std::slice::from_mut(sample))
                .unwrap();
            scalar_notes.extend(scalar_ep.notes.iter().map(|&(off, note)| (i + off, note)));
        }
        assert_eq!(
            block_ep.notes, scalar_notes,
            "cb={cb}: batched instrument notes diverged from scalar"
        );
        for i in 0..QUANTUM {
            assert_eq!(
                [block_out[i][0].to_bits(), block_out[i][1].to_bits()],
                [scalar_out[i][0].to_bits(), scalar_out[i][1].to_bits()],
                "cb={cb} frame={i}: batched instrument PCM diverged from scalar"
            );
        }
    }
}

#[test]
fn live_compressor_sidechain_with_playing_vst3_instrument_succeeds_without_stop() {
    let (mut editor, identity) = fixture();
    let synth_track = editor.project().tracks()[0].id();

    // Add a kick audio track carrying a loud steady signal.
    let Created::Imported {
        track: kick_track,
        asset,
        ..
    } = editor
        .execute(Command::from(
            hex_project::ClipCommand::ImportPreparedAudioTrack {
                name: "kick".into(),
                path: "kick.wav".into(),
                source_sample_rate: 48_000,
                source_frames: 2_048,
                playback_frames: 2_048,
                conversion_version: hex_project::IDENTITY_CONVERSION,
            },
        ))
        .unwrap()
    else {
        panic!("kick track");
    };
    let mut media = std::collections::BTreeMap::new();
    media.insert(
        asset,
        crate::Audio::new(48_000, vec![[0.85, 0.85]; 2_048]).unwrap(),
    );

    // Add a latency-bearing Limiter before the Compressor on the synth track so
    // the graph runs with active compensation (`main_latency > 0`), matching a
    // real project with latency-bearing devices + playing VST3 instruments.
    editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track: synth_track,
            before: None,
            state: hex_devices::limiter::LimiterDefinition
                .default_state()
                .unwrap(),
        }))
        .unwrap();
    let mut comp_state = hex_devices::compressor::COMPRESSOR_DEFINITION
        .default_state()
        .unwrap();
    comp_state = hex_devices::compressor::COMPRESSOR_DEFINITION
        .patch_parameter(
            &comp_state,
            hex_devices::compressor::parameter::THRESHOLD,
            ParameterValue::Float(-30.0),
        )
        .unwrap();
    comp_state = hex_devices::compressor::COMPRESSOR_DEFINITION
        .patch_parameter(
            &comp_state,
            hex_devices::compressor::parameter::RATIO,
            ParameterValue::Float(10.0),
        )
        .unwrap();
    comp_state = hex_devices::compressor::COMPRESSOR_DEFINITION
        .patch_parameter(
            &comp_state,
            hex_devices::compressor::parameter::ATTACK,
            ParameterValue::Float(0.1),
        )
        .unwrap();
    let Created::Device(compressor) = editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track: synth_track,
            before: None,
            state: comp_state,
        }))
        .unwrap()
    else {
        panic!("compressor");
    };

    let prepare_with_comp = |editor: &Editor| {
        let definition = InstrumentDefinition {
            identity,
            second: None,
            paired_move_timing: false,
            instrument_profile: true,
            epoch: 1,
        };
        let definitions: [&dyn NativeDeviceDefinition; 4] = [
            &definition,
            &hex_devices::delay::DelayDefinition,
            &hex_devices::limiter::LimiterDefinition,
            &hex_devices::compressor::COMPRESSOR_DEFINITION,
        ];
        let registry = NativeDeviceRegistry::new(&definitions).unwrap();
        Arc::new(
            PreparedRevision::prepare_with_effect_registry(
                editor.project(),
                &media,
                Arc::new(SineTable::new()),
                None,
                &registry,
            )
            .unwrap(),
        )
    };

    let base_rev = prepare_with_comp(&editor);
    assert!(base_rev.arrangement().main_latency_frames() > 0);
    let mut current = SessionPlayback::new(Arc::clone(&base_rev)).unwrap();
    current.apply(SessionPlaybackCommand::Play).unwrap();
    let mut ep = NoteEndpoint {
        instrument_sample: 0.25,
        ..NoteEndpoint::default()
    };
    let mut warm = [[0.0_f32; 2]; 128];
    ep.render(&mut current, &mut warm).unwrap();

    // Case A (arrival-preserving): kick latency (0) <= compressor input arrival.
    // Routing the sidechain while the VST3 instrument note is actively held must
    // apply seamlessly without INCOMPATIBLE_HANDOFF or stopping playback.
    editor
        .execute(Command::from(hex_project::RoutingCommand::SetSidechain {
            device: compressor,
            source: Some(kick_track),
        }))
        .unwrap();
    let mut keyed = SessionPlayback::new(prepare_with_comp(&editor)).unwrap();
    let report = keyed
        .try_inherit_state_from(&mut current)
        .expect("arrival-preserving sidechain edit while VST3 instrument plays must succeed");
    assert!(!report.running_audio_restart());
    let mut post_key = [[0.0_f32; 2]; 64];
    ep.render(&mut keyed, &mut post_key).unwrap();

    // Removing the sidechain while still playing also succeeds seamlessly.
    editor
        .execute(Command::from(hex_project::RoutingCommand::SetSidechain {
            device: compressor,
            source: None,
        }))
        .unwrap();
    let mut unkeyed = SessionPlayback::new(prepare_with_comp(&editor)).unwrap();
    let report = unkeyed
        .try_inherit_state_from(&mut keyed)
        .expect("removing arrival-preserving sidechain while VST3 instrument plays must succeed");
    assert!(!report.running_audio_restart());

    // Case B (arrival-shifting): put a higher-latency Limiter on the kick track
    // while removing the Limiter from the synth track so routing kick -> compressor
    // increases the compressor's arrival. A continuous-insert handoff must request
    // DeviceInsertNeedsConfirmation (not INCOMPATIBLE_HANDOFF), and the confirmed
    // cut at pause must succeed while keeping the VST3 instrument worker alive.
    let synth_limiter = editor.project().track(synth_track).unwrap().devices()[0].id();
    editor
        .execute(Command::from(hex_project::DeviceCommand::RemoveDevice(
            synth_limiter,
        )))
        .unwrap();
    editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track: kick_track,
            before: None,
            state: hex_devices::limiter::LimiterDefinition
                .default_state()
                .unwrap(),
        }))
        .unwrap();
    let mut running = SessionPlayback::new(prepare_with_comp(&editor)).unwrap();
    running.apply(SessionPlaybackCommand::Play).unwrap();
    let mut warm_b = [[0.0_f32; 2]; 128];
    ep.render(&mut running, &mut warm_b).unwrap();

    editor
        .execute(Command::from(hex_project::RoutingCommand::SetSidechain {
            device: compressor,
            source: Some(kick_track),
        }))
        .unwrap();
    let shifted_rev = prepare_with_comp(&editor);

    let mut attempt1 = SessionPlayback::new(Arc::clone(&shifted_rev)).unwrap();
    attempt1.handoff_policy.require_continuous_insert = true;
    assert_eq!(
        attempt1.try_inherit_state_from(&mut running),
        Err(SessionPlaybackError::DeviceInsertNeedsConfirmation),
        "arrival-shifting sidechain with playing VST3 instrument must offer cut confirmation"
    );

    // After fading/pausing at the cut, the confirmed cut succeeds with VST3 intact.
    running.apply(SessionPlaybackCommand::Pause).unwrap();
    let mut confirmed = SessionPlayback::new(shifted_rev).unwrap();
    confirmed
        .try_inherit_state_at_device_insert_cut(&mut running)
        .expect("confirmed sidechain cut with held VST3 instrument must succeed");
}

#[test]
fn visual_track_reorder_preserves_compensated_playback_and_playing_vst3_instrument() {
    let (mut editor, identity) = fixture();
    let synth_track = editor.project().tracks()[0].id();

    let Created::Imported {
        track: kick_track,
        asset: kick_asset,
        ..
    } = editor
        .execute(Command::from(
            hex_project::ClipCommand::ImportPreparedAudioTrack {
                name: "kick".into(),
                path: "kick.wav".into(),
                source_sample_rate: 48_000,
                source_frames: 2_048,
                playback_frames: 2_048,
                conversion_version: hex_project::IDENTITY_CONVERSION,
            },
        ))
        .unwrap()
    else {
        panic!("kick track");
    };
    let Created::Imported {
        track: pad_track,
        asset: pad_asset,
        ..
    } = editor
        .execute(Command::from(
            hex_project::ClipCommand::ImportPreparedAudioTrack {
                name: "pad".into(),
                path: "pad.wav".into(),
                source_sample_rate: 48_000,
                source_frames: 2_048,
                playback_frames: 2_048,
                conversion_version: hex_project::IDENTITY_CONVERSION,
            },
        ))
        .unwrap()
    else {
        panic!("pad track");
    };
    let Created::Track(_group) = editor
        .execute(Command::from(hex_project::TrackCommand::GroupTracks {
            tracks: hex_project::TrackSelectionIds::new(&[pad_track]).unwrap(),
            name: "pads".into(),
        }))
        .unwrap()
    else {
        panic!("group");
    };
    let mut media = std::collections::BTreeMap::new();
    media.insert(
        kick_asset,
        crate::Audio::new(48_000, vec![[0.4, -0.2]; 2_048]).unwrap(),
    );
    media.insert(
        pad_asset,
        crate::Audio::new(48_000, vec![[0.15, 0.25]; 2_048]).unwrap(),
    );

    // Add a latency-bearing Limiter + sidechained Compressor on synth_track so
    // latency compensation, group routing, and sidechain routes are all active.
    editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track: synth_track,
            before: None,
            state: hex_devices::limiter::LimiterDefinition
                .default_state()
                .unwrap(),
        }))
        .unwrap();
    let Created::Device(compressor) = editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track: synth_track,
            before: None,
            state: hex_devices::compressor::COMPRESSOR_DEFINITION
                .default_state()
                .unwrap(),
        }))
        .unwrap()
    else {
        panic!("compressor");
    };
    editor
        .execute(Command::from(hex_project::RoutingCommand::SetSidechain {
            device: compressor,
            source: Some(kick_track),
        }))
        .unwrap();

    let prepare_rev = |editor: &Editor| {
        let definition = InstrumentDefinition {
            identity,
            second: None,
            paired_move_timing: false,
            instrument_profile: true,
            epoch: 1,
        };
        let definitions: [&dyn NativeDeviceDefinition; 3] = [
            &definition,
            &hex_devices::limiter::LimiterDefinition,
            &hex_devices::compressor::COMPRESSOR_DEFINITION,
        ];
        let registry = NativeDeviceRegistry::new(&definitions).unwrap();
        Arc::new(
            PreparedRevision::prepare_with_effect_registry(
                editor.project(),
                &media,
                Arc::new(SineTable::new()),
                None,
                &registry,
            )
            .unwrap(),
        )
    };

    let base_rev = prepare_rev(&editor);
    assert!(base_rev.arrangement().main_latency_frames() > 0);
    let mut current = SessionPlayback::new(Arc::clone(&base_rev)).unwrap();
    let mut reference = SessionPlayback::new(base_rev).unwrap();
    current.apply(SessionPlaybackCommand::Play).unwrap();
    reference.apply(SessionPlaybackCommand::Play).unwrap();
    let mut ep_live = NoteEndpoint {
        instrument_sample: 0.25,
        ..NoteEndpoint::default()
    };
    let mut ep_ref = NoteEndpoint {
        instrument_sample: 0.25,
        ..NoteEndpoint::default()
    };
    let mut warm_live = [[0.0_f32; 2]; 128];
    let mut warm_ref = [[0.0_f32; 2]; 128];
    ep_live.render(&mut current, &mut warm_live).unwrap();
    ep_ref.render(&mut reference, &mut warm_ref).unwrap();

    // Purely visual reorder: move kick_track before synth_track. Every track's
    // signal route and latency stay intact; compensation history and the
    // playing VST3 instrument must transfer without restart or refusal.
    editor
        .execute(Command::from(hex_project::TrackCommand::MoveTrackBefore {
            track: kick_track,
            before: Some(synth_track),
        }))
        .unwrap();
    let reordered_rev = prepare_rev(&editor);
    let mut reordered = SessionPlayback::new(reordered_rev).unwrap();
    reordered
        .preview_stream_handoff_with_continuation_and_report(
            &mut current,
            HandoffPreviewSpec {
                maximum_frames: 64,
                playing: None,
                ordinary: true,
                fenced_restart: false,
                continuation: None,
                anchor: None,
            },
            &mut |_| Ok(()),
        )
        .expect("visual track reorder streaming preflight must succeed with playing VST3");
    let report = reordered
        .try_inherit_state_live_from(&mut current)
        .expect("visual track reorder live handoff must succeed with playing VST3");
    assert!(!report.running_audio_restart());

    let mut actual = [[0.0_f32; 2]; 128];
    let mut expected = [[0.0_f32; 2]; 128];
    ep_live.render(&mut reordered, &mut actual).unwrap();
    ep_ref.render(&mut reference, &mut expected).unwrap();
    assert_eq!(actual, expected, "visual reorder must keep audio identical");
}

#[test]
fn adding_and_removing_streamed_audio_track_preserves_compensated_playback_and_playing_vst3_instrument()
 {
    streamed_track_edits(StreamedEdit::Plain);
}

#[test]
fn live_streamed_audio_track_with_effects_preserves_held_instrument() {
    streamed_track_edits(StreamedEdit::WithEffects);
}

#[test]
fn imported_effects_cannot_reuse_retimed_group_history() {
    streamed_track_edits(StreamedEdit::RetimesSibling);
}

#[test]
fn live_two_track_bounce_and_mute_keeps_playing_instrument_and_solo() {
    streamed_track_edits(StreamedEdit::Batch(BatchEdit::Bounce));
}

#[test]
fn live_two_track_duplicate_keeps_playing_instrument_and_solo() {
    streamed_track_edits(StreamedEdit::Batch(BatchEdit::Duplicate));
}

#[derive(Clone, Copy, Debug)]
enum BatchEdit {
    Bounce,
    Duplicate,
}

enum StreamedEdit {
    Plain,
    WithEffects,
    RetimesSibling,
    Batch(BatchEdit),
}

fn streamed_track_edits(edit: StreamedEdit) {
    use crate::native_device_resources::{PreparedDeviceResources, ResidentDeviceAssets};
    use crate::{BorrowedMediaPage, MediaPages, StreamSourceKey, StreamedSourceMetadata};
    use std::collections::BTreeMap;
    use std::sync::atomic::AtomicBool;

    struct MultiPages<'a> {
        pages: BTreeMap<StreamSourceKey, &'a [Frame]>,
    }
    impl MediaPages for MultiPages<'_> {
        fn page(&mut self, key: StreamSourceKey, index: u64) -> Option<BorrowedMediaPage<'_>> {
            assert_eq!(index, 0);
            self.pages.get(&key).map(|frames| BorrowedMediaPage {
                page_index: index,
                frames,
            })
        }
        fn request_page(&mut self, _: StreamSourceKey, _: u64) {
            panic!("all test pages are resident in fixture map");
        }
    }

    let rate = if matches!(edit, StreamedEdit::Plain) {
        48_000
    } else {
        44_100
    };
    let (mut editor, identity) = fixture_at_rate(rate, BeatTime::ONE);
    let synth_track = editor.project().tracks()[0].id();
    editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track: synth_track,
            before: None,
            state: hex_devices::limiter::LimiterDefinition
                .default_state()
                .unwrap(),
        }))
        .unwrap();
    let Created::Imported {
        track: existing_audio,
        asset: existing_asset,
        ..
    } = editor
        .execute(Command::from(
            hex_project::ClipCommand::ImportPreparedAudioTrack {
                name: "existing".into(),
                path: "existing.wav".into(),
                source_sample_rate: rate,
                source_frames: 1_024,
                playback_frames: 1_024,
                conversion_version: hex_project::IDENTITY_CONVERSION,
            },
        ))
        .unwrap()
    else {
        panic!("existing audio track");
    };
    let Created::Track(group) = editor
        .execute(Command::from(hex_project::TrackCommand::GroupTracks {
            tracks: hex_project::TrackSelectionIds::new(&[existing_audio]).unwrap(),
            name: "audio group".into(),
        }))
        .unwrap()
    else {
        panic!("group");
    };

    let existing_key = StreamSourceKey::new(1, existing_asset);
    let mut sources = BTreeMap::from([(
        existing_asset,
        crate::compile::PreparedAudioSource::Streamed(Arc::new(
            StreamedSourceMetadata::new(
                existing_key,
                rate,
                rate,
                1_024,
                1_024,
                hex_project::IDENTITY_CONVERSION,
                [1; 32],
            )
            .unwrap(),
        )),
    )]);
    let cancel = AtomicBool::new(false);
    let sine = Arc::new(SineTable::new());
    let prepare_streamed = |project: &hex_project::Project,
                            sources: &BTreeMap<
        hex_project::AssetId,
        crate::compile::PreparedAudioSource,
    >,
                            epoch| {
        let definition = InstrumentDefinition {
            identity,
            second: None,
            paired_move_timing: false,
            instrument_profile: true,
            epoch,
        };
        let definitions: [&dyn NativeDeviceDefinition; 2] =
            [&definition, &hex_devices::limiter::LimiterDefinition];
        let registry = NativeDeviceRegistry::new(&definitions).unwrap();
        let resources = PreparedDeviceResources::prepare_on_control(
            &ResidentDeviceAssets::default(),
            project,
            1 << 20,
            &cancel,
        )
        .unwrap();
        let transforms = crate::audio_transform::AudioTransformPreparation::default();
        let revision =
            PreparedRevision::prepare_with_prepared_audio_sources_device_resources_and_effect_registry(
                project,
                sources,
                1,
                crate::PreparedDeviceResourcesInputs {
                    sine_table: Arc::clone(&sine),
                    previous_session: None,
                    transforms: &transforms,
                    resources: &resources,
                    max_scan_frames: 128,
                    cancel: &cancel,
                },
                &registry,
                None,
            )
            .unwrap();
        assert!(revision.contains_streamed_sources());
        SessionPlayback::new_with_device_resources(Arc::new(revision), &resources).unwrap()
    };

    let existing_samples = vec![[0.2, 0.2]; 1_024];
    let added_samples = vec![[0.3, -0.3]; 1_024];
    let mut pages = MultiPages {
        pages: BTreeMap::from([(existing_key, existing_samples.as_slice())]),
    };

    let mut current = prepare_streamed(editor.project(), &sources, 1);
    assert!(current.revision.arrangement().main_latency_frames() > 0);
    current.apply(SessionPlaybackCommand::Play).unwrap();
    let mut ep = NoteEndpoint {
        instrument_sample: 0.25,
        ..NoteEndpoint::default()
    };
    let mut warm = [[0.0_f32; 2]; 128];
    current
        .render_with_foreign_processors(&mut warm, Some(&mut pages), None, None, &mut ep)
        .unwrap();

    // A library drop at Main keeps every existing arrival time. Inserting
    // its limiter inside the group instead would delay a playing sibling.
    let inside_group = !matches!(edit, StreamedEdit::WithEffects);
    let Created::Imported {
        track: added_track,
        asset: added_asset,
        ..
    } = editor
        .execute(Command::from(
            hex_project::ClipCommand::ImportPreparedAudioTrackAt {
                name: "bounced".into(),
                before_track: inside_group.then_some(existing_audio),
                start: 0,
                path: "bounced.wav".into(),
                source_sample_rate: rate,
                source_frames: 1_024,
                playback_frames: 1_024,
                conversion_version: hex_project::IDENTITY_CONVERSION,
            },
        ))
        .unwrap()
    else {
        panic!("added track");
    };
    assert_eq!(
        editor.project().track(added_track).unwrap().parent_group(),
        inside_group.then_some(group)
    );
    if matches!(
        edit,
        StreamedEdit::WithEffects | StreamedEdit::RetimesSibling
    ) {
        editor
            .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track: added_track,
                before: None,
                state: hex_devices::limiter::LimiterDefinition
                    .default_state()
                    .unwrap(),
            }))
            .unwrap();
    }
    let added_key = StreamSourceKey::new(1, added_asset);
    sources.insert(
        added_asset,
        crate::compile::PreparedAudioSource::Streamed(Arc::new(
            StreamedSourceMetadata::new(
                added_key,
                rate,
                rate,
                1_024,
                1_024,
                hex_project::IDENTITY_CONVERSION,
                [2; 32],
            )
            .unwrap(),
        )),
    );
    pages.pages.insert(added_key, added_samples.as_slice());

    let mut after_add = prepare_streamed(editor.project(), &sources, 1);
    if matches!(edit, StreamedEdit::RetimesSibling) {
        let target = after_add.compensation.as_ref().unwrap();
        let donor = current.compensation.as_ref().unwrap();
        let owner = crate::signal_graph::FreshHistory::Track(added_track);
        assert!(!target.can_copy_from(donor, Some(owner)));
        return;
    }
    let mut demanded_added = false;
    after_add
        .preview_stream_handoff_with_continuation_and_report(
            &mut current,
            HandoffPreviewSpec {
                maximum_frames: 64,
                playing: None,
                ordinary: true,
                fenced_restart: false,
                continuation: None,
                anchor: None,
            },
            &mut |extent| {
                if extent.source == crate::StreamResourceKey::Audio(added_key) {
                    demanded_added = true;
                }
                Ok(())
            },
        )
        .expect("adding streamed audio track must pass streaming preflight with playing VST3");
    assert!(
        demanded_added,
        "streaming preflight must demand pages for the newly added audio track"
    );
    let report = after_add
        .try_inherit_state_live_from(&mut current)
        .expect("adding streamed audio track must inherit live with playing VST3");
    assert!(!report.running_audio_restart());

    let mut after_add_out = [[0.0_f32; 2]; 128];
    ep.next_offset = 0;
    after_add
        .render_with_foreign_processors(&mut after_add_out, Some(&mut pages), None, None, &mut ep)
        .unwrap();
    assert!(
        after_add_out
            .iter()
            .any(|frame| (frame[0] - frame[1]).abs() > 0.2),
        "newly added streamed audio track must become audible after handoff"
    );

    if matches!(edit, StreamedEdit::WithEffects) {
        assert_eq!(ep.notes.len(), 1);
        assert_eq!(ep.notes[0].1.kind, On);
        editor
            .execute(Command::from(hex_project::TrackCommand::ToggleMute(
                added_track,
            )))
            .unwrap();
        let mut next = prepare_streamed(editor.project(), &sources, 1);
        let cursor = after_add.performance_frame();
        let report = next.try_inherit_state_live_from(&mut after_add).unwrap();
        assert!(!report.running_audio_restart());
        assert_eq!(next.performance_frame(), cursor);
        ep.next_offset = 0;
        let mut block = [[0.; 2]; 128];
        next.render_with_foreign_processors(&mut block, Some(&mut pages), None, None, &mut ep)
            .unwrap();
        assert_eq!(ep.notes.len(), 1);
        assert!(block.last().unwrap()[0].abs() > 0.001);
        assert_eq!(block.last().unwrap()[0], block.last().unwrap()[1]);
        return;
    }
    if let StreamedEdit::Batch(batch) = edit {
        let tracks = [added_track, existing_audio];
        let command = match batch {
            BatchEdit::Duplicate => Command::from(hex_project::TrackCommand::DuplicateTracks {
                tracks: hex_project::TrackSelectionIds::new(&tracks).unwrap(),
                without_clips: false,
            }),
            BatchEdit::Bounce => {
                let target = hex_project::BounceTarget::Clips(
                    tracks
                        .iter()
                        .map(|&id| editor.project().track(id).unwrap().clips()[0].id())
                        .collect(),
                );
                let files = editor
                    .project()
                    .plan_arrangement_bounce(&target, false)
                    .unwrap()
                    .into_iter()
                    .map(|part| hex_project::BounceFile {
                        source: part.source,
                        track: part.track,
                        start: part.start,
                        frames: part.end - part.start,
                        path: format!("print-{}.wav", part.track.value()).into(),
                    })
                    .collect();
                Command::from(hex_project::ClipCommand::CommitArrangementBounce {
                    target,
                    in_place: false,
                    adoption: hex_project::BounceAdoption::NewTracksMutingSources,
                    files,
                })
            }
        };
        let before = editor.project().clone();
        editor.execute(command).unwrap();
        assert_eq!(editor.project().tracks().len(), before.tracks().len() + 2);
        for asset in editor
            .project()
            .assets()
            .filter(|asset| before.asset(asset.id()).is_none())
        {
            let key = StreamSourceKey::new(1, asset.id());
            sources.insert(
                asset.id(),
                crate::compile::PreparedAudioSource::Streamed(Arc::new(
                    StreamedSourceMetadata::new(
                        key,
                        rate,
                        rate,
                        1024,
                        1024,
                        hex_project::IDENTITY_CONVERSION,
                        [3; 32],
                    )
                    .unwrap(),
                )),
            );
            pages.pages.insert(key, added_samples.as_slice());
        }
        let after = editor.project().clone();
        let mut playing = after_add;
        assert_eq!(ep.notes.len(), 1);
        assert_eq!(ep.notes[0].1.kind, On);
        for step in ["edit", "solo", "unsolo", "undo", "redo"] {
            match step {
                "unsolo" => {
                    assert!(editor.undo());
                    assert_eq!(editor.project(), &after);
                }
                "undo" => {
                    assert!(editor.undo());
                    // Issued identities are never reused after Undo.
                    let mut expected = before.snapshot();
                    expected.next_id = after.snapshot().next_id;
                    assert_eq!(editor.project().snapshot(), expected);
                }
                "redo" => {
                    assert!(editor.redo());
                    assert_eq!(editor.project(), &after);
                }
                "solo" => {
                    editor
                        .execute(Command::from(hex_project::TrackCommand::ToggleSolo {
                            track: synth_track,
                            exclusive: true,
                        }))
                        .unwrap();
                }
                _ => {}
            }
            let mut next = prepare_streamed(editor.project(), &sources, 1);
            let cursor = playing.performance_frame();
            if step == "edit" {
                // Changing the hosted worker during the batch still refuses.
                // The following valid publication must use the untouched donor.
                let mut changed = prepare_streamed(editor.project(), &sources, 2);
                assert!(changed.try_inherit_state_live_from(&mut playing).is_err());
                assert_eq!(playing.performance_frame(), cursor);
                // A stale boundary must never exclude an existing track.
                assert!(!next.compensation.as_ref().unwrap().can_copy_from(
                    playing.compensation.as_ref().unwrap(),
                    Some(crate::signal_graph::FreshHistory::AudioBatch {
                        first: existing_audio,
                        removing: false,
                    }),
                ));
            }
            next.preview_stream_handoff_with_continuation_and_report(
                &mut playing,
                HandoffPreviewSpec {
                    maximum_frames: 128,
                    playing: None,
                    ordinary: true,
                    fenced_restart: false,
                    continuation: None,
                    anchor: None,
                },
                &mut |_| Ok(()),
            )
            .unwrap_or_else(|e| panic!("{batch:?} {step} stream preflight: {e:?}"));
            let report = next
                .try_inherit_state_live_from(&mut playing)
                .unwrap_or_else(|e| panic!("{batch:?} {step} commit: {e:?}"));
            assert!(!report.running_audio_restart());
            assert_eq!(next.performance_frame(), cursor);
            ep.next_offset = 0;
            let mut block = [[0.; 2]; 128];
            next.render_with_foreign_processors(&mut block, Some(&mut pages), None, None, &mut ep)
                .unwrap();
            assert_eq!(next.performance_frame(), cursor + 128);
            assert!(block.iter().flatten().any(|v| v.abs() > 0.001));
            assert_eq!(ep.notes.len(), 1, "{step} must preserve the held note");
            playing = next;
        }
        return;
    }

    // Removing that plain audio track again (e.g. cancelling a live new-track
    // drag preview) must also succeed seamlessly while the VST3 instrument plays.
    editor
        .execute(Command::from(hex_project::TrackCommand::RemoveTrack(
            added_track,
        )))
        .unwrap();
    let mut after_remove = prepare_streamed(editor.project(), &sources, 1);
    after_remove
        .preview_stream_handoff_with_continuation_and_report(
            &mut after_add,
            HandoffPreviewSpec {
                maximum_frames: 64,
                playing: None,
                ordinary: true,
                fenced_restart: false,
                continuation: None,
                anchor: None,
            },
            &mut |_| Ok(()),
        )
        .expect("removing streamed audio track must pass streaming preflight with playing VST3");
    let report = after_remove
        .try_inherit_state_live_from(&mut after_add)
        .expect("removing streamed audio track must inherit live with playing VST3");
    assert!(!report.running_audio_restart());
    let mut after_remove_out = [[0.0_f32; 2]; 64];
    ep.next_offset = 0;
    after_remove
        .render_with_foreign_processors(
            &mut after_remove_out,
            Some(&mut pages),
            None,
            None,
            &mut ep,
        )
        .unwrap();
}

#[test]
fn live_track_input_assignment_preserves_a_playing_vst3_instrument() {
    let mut f = crate::signal_graph::tests::fixture_at_rate(&[&[]], 8192, 44_100);
    let audio = f.tracks[0];
    let asset = f.editor.project().track(audio).unwrap().clips()[0].asset();
    f.media.insert(
        asset,
        crate::Audio::new(44_100, vec![[0.125, 0.0]; 8192]).unwrap(),
    );
    let editor = &mut f.editor;
    let (_, identity) = add_second_synth(editor);
    let mut empty_track = |name: &str| {
        let Created::Track(track) = editor
            .execute(Command::from(hex_project::TrackCommand::AddTrack {
                name: name.into(),
            }))
            .unwrap()
        else {
            panic!("empty track")
        };
        track
    };
    let source = empty_track("keys");
    let destination = empty_track("print");
    let prepare = |editor: &Editor| {
        let revision =
            prepare_instruments_with_media(editor, identity, None, true, 1, &f.media).unwrap();
        SessionPlayback::new(revision).unwrap()
    };
    let mut playing = prepare(editor);
    playing
        .play_from_with_note_chase(128, crate::NoteChase::On)
        .unwrap();
    let mut endpoint = MultiEndpoint::default();
    let mut frames = [[0.0; 2]; 128];
    endpoint.render(&mut playing, &mut frames).unwrap();
    assert!(endpoint.notes.iter().any(|(_, _, n)| n.kind == On));
    endpoint.notes.clear();
    // The test instrument delays the audio paths by 19 frames. Existing
    // alignment history must still arrive once after each input change.
    let mut previous = [0.375, 0.25];
    for (input, expected) in [
        (Some(source), [0.375, 0.25]),
        (Some(audio), [0.5, 0.25]),
        (None, [0.375, 0.25]),
    ] {
        editor
            .execute(Command::from(
                hex_project::RoutingCommand::AssignTrackAudioInput {
                    destination,
                    source: input.map(hex_project::RoutingOwner::Track),
                },
            ))
            .unwrap();
        let mut next = prepare(editor);
        let cursor = playing.performance_frame();
        next.preview_stream_handoff_with_scope(&mut playing, 128, None, &mut |_| Ok(()), true)
            .unwrap();
        next.try_inherit_state_live_from(&mut playing).unwrap();
        assert_eq!(next.performance_frame(), cursor);
        endpoint.render(&mut next, &mut frames).unwrap();
        assert_eq!(frames[..19], [previous; 19]);
        assert_eq!(frames[19..], [expected; 109]);
        previous = expected;
        assert!(
            endpoint.notes.is_empty(),
            "a route must not retrigger a held note"
        );
        playing = next;
    }
}

#[test]
fn live_v_paste_restarts_audio_history_without_cutting_a_held_vst3_note() {
    let mut f = crate::signal_graph::tests::fixture_at_rate(&[&[]], 8192, 44_100);
    let track = f.tracks[0];
    let asset = f.editor.project().track(track).unwrap().clips()[0].asset();
    let mut pcm = vec![[0.0; 2]; 8192];
    pcm[0] = [0.25, 0.0];
    f.media
        .insert(asset, crate::Audio::new(44_100, pcm).unwrap());
    let (_, identity) = add_second_synth(&mut f.editor);
    let prepare = |editor: &Editor, epoch| {
        let revision =
            prepare_instruments_with_media(editor, identity, None, true, epoch, &f.media).unwrap();
        SessionPlayback::new(revision).unwrap()
    };
    let mut playing = prepare(&f.editor, 1);
    let mut endpoint = MultiEndpoint::default();
    playing
        .play_from_with_note_chase(128, crate::NoteChase::On)
        .unwrap();
    let mut frames = [[0.0; 2]; 128];
    endpoint.render(&mut playing, &mut frames).unwrap();
    assert!(endpoint.notes.iter().any(|(_, _, n)| n.kind == On));
    endpoint.notes.clear();

    for start in [128, 256] {
        f.editor
            .execute_audio_imports_with_warp_prepared(
                vec![Command::from(
                    hex_project::ClipCommand::ImportExistingAudio {
                        asset,
                        placement: hex_project::ExistingAudioPlacement::Clip {
                            track,
                            start,
                            overwrite: true,
                        },
                    },
                )],
                hex_project::AudioImportWarp::Off,
                |_, _| Ok::<(), Invalid>(()),
            )
            .unwrap();
        let candidate = |epoch| {
            let mut next = prepare(&f.editor, epoch);
            next.arm_browser_audition(
                track,
                start,
                crate::playback::BrowserAuditionTiming {
                    live_paste: None,
                    grid: hex_project::ResolvedInputGrid::off(),
                    output_identity: 7,
                    transport_epoch: 1,
                },
            );
            next.bind_browser_audition_transport(7, 1);
            next.request_live_restart();
            next
        };
        let mut replacement = candidate(2);
        assert!(matches!(
            replacement.preview_stream_handoff_with_scope(
                &mut playing,
                128,
                None,
                &mut |_| Ok(()),
                true
            ),
            Err(super::super::foreign_arrangement::INCOMPATIBLE_HANDOFF)
        ));
        let mut next = candidate(1);
        let cursor = playing.performance_frame();
        next.preview_stream_handoff_with_scope(&mut playing, 128, None, &mut |_| Ok(()), true)
            .unwrap();
        next.try_inherit_state_live_from(&mut playing).unwrap();
        next.inherit_browser_audition(&playing);
        assert_eq!(next.performance_frame(), cursor);
        endpoint.render(&mut next, &mut frames).unwrap();
        // The pasted impulse is left-only and the instrument is centered.
        // It must arrive exactly once at the compensated output frame.
        let latency = next.main_output_latency_frames() as usize;
        assert_eq!(latency, 19);
        let attacks: Vec<_> = frames
            .iter()
            .enumerate()
            .filter_map(|(i, [l, r])| (l > r).then_some(i))
            .collect();
        assert_eq!(attacks, [latency]);
        assert!(endpoint.notes.is_empty(), "held instrument retriggered");
        playing = next;
    }
    for _ in 0..256 {
        endpoint.render(&mut playing, &mut frames).unwrap();
        if !endpoint.notes.is_empty() {
            break;
        }
    }
    assert_eq!(endpoint.notes.len(), 1);
    assert_eq!(endpoint.notes[0].2.kind, Off);
}

#[test]
fn keyboard_selection_preserves_both_vst3_gates_and_routes_new_keys() {
    use crate::playback::{Playback, PlaybackCommand};
    let (mut editor, first) = fixture();
    let a = editor.project().tracks()[0].id();
    let (b, second) = add_second_synth(&mut editor);
    let revision = prepare_instruments(&editor, first, Some(second), true, 1).unwrap();
    let mut active = Playback::from_prepared(Arc::clone(&revision));
    active.apply(PlaybackCommand::Play);
    let mut endpoint = MultiEndpoint::default();
    let mut frames = [[0.0; 2]; 128];
    active
        .render_with_foreign_processors(&mut frames, None, None, None, &mut endpoint)
        .unwrap();
    assert_eq!(endpoint.notes.len(), 2);
    for track in [a, b, a, b] {
        let keys = Arc::new(hex_live_input::ComputerKeyboardInput::default());
        let mut next = Playback::from_prepared(Arc::clone(&revision));
        next.prepare_computer_keyboard(editor.project(), track, Arc::clone(&keys))
            .unwrap();
        next.request_keyboard_selection();
        next.try_inherit_runtime_in_control_context(&mut active, Some(1), Some(1))
            .unwrap();
        active.cancel_computer_keyboard();
        endpoint.notes.clear();
        next.render_with_foreign_processors(&mut frames, None, None, None, &mut endpoint)
            .unwrap();
        assert!(endpoint.notes.is_empty());
        assert!(frames.iter().all(|frame| frame[0] > 0.0));
        let device = editor
            .project()
            .track(track)
            .unwrap()
            .instrument()
            .unwrap()
            .id()
            .value();
        for (key, kind) in [(Some((73, 100, 1)), On), (None, Off)] {
            keys.set_key(0, key).unwrap();
            endpoint.notes.clear();
            next.render_with_foreign_processors(&mut frames, None, None, None, &mut endpoint)
                .unwrap();
            assert_eq!(endpoint.notes.len(), 1);
            let (owner, _, note) = endpoint.notes[0];
            assert_eq!(owner, device);
            assert_eq!(note.pitch, 73);
            assert_eq!(note.kind, kind);
        }
        active = next;
    }
}

#[test]
fn live_range_delete_updates_audio_without_cutting_a_held_vst3_note() {
    let mut f = crate::signal_graph::tests::fixture_at_rate(&[&[]], 8192, 44_100);
    let track = f.tracks[0];
    let asset = f.editor.project().track(track).unwrap().clips()[0].asset();
    let pcm = vec![[0.25, 0.0]; 8192];
    f.media
        .insert(asset, crate::Audio::new(44_100, pcm).unwrap());
    let (_, identity) = add_second_synth(&mut f.editor);
    let prepare = |editor: &Editor, epoch| {
        let revision =
            prepare_instruments_with_media(editor, identity, None, true, epoch, &f.media).unwrap();
        SessionPlayback::new(revision).unwrap()
    };
    let mut playing = prepare(&f.editor, 1);
    let mut endpoint = MultiEndpoint::default();
    playing
        .play_from_with_note_chase(128, crate::NoteChase::On)
        .unwrap();
    let mut frames = [[0.0; 2]; 128];
    endpoint.render(&mut playing, &mut frames).unwrap();
    assert!(endpoint.notes.iter().any(|(_, _, n)| n.kind == On));
    endpoint.notes.clear();

    assert!(frames[127][0] > frames[127][1]);
    f.editor
        .execute(Command::from(hex_project::ClipCommand::DeleteTimeRange {
            range: hex_project::TimeRange::new(vec![track], 256, 384).unwrap(),
        }))
        .unwrap();
    let candidate = |epoch| {
        let mut next = prepare(&f.editor, epoch);
        next.request_live_restart();
        next
    };
    let mut replacement = candidate(2);
    assert!(matches!(
        replacement.preview_stream_handoff_with_scope(
            &mut playing,
            128,
            None,
            &mut |_| Ok(()),
            true
        ),
        Err(super::super::foreign_arrangement::INCOMPATIBLE_HANDOFF)
    ));
    let mut next = candidate(1);
    let cursor = playing.performance_frame();
    next.preview_stream_handoff_with_scope(&mut playing, 128, None, &mut |_| Ok(()), true)
        .unwrap();
    next.try_inherit_state_live_from(&mut playing).unwrap();

    assert_eq!(next.performance_frame(), cursor);
    endpoint.render(&mut next, &mut frames).unwrap();
    assert_eq!(frames[127][0], frames[127][1]);
    assert!(frames[127][1] > 0.0);
    endpoint.render(&mut next, &mut frames).unwrap();
    assert!(frames[127][0] > frames[127][1]);
    assert!(endpoint.notes.is_empty(), "held instrument retriggered");
    playing = next;
    for _ in 0..256 {
        endpoint.render(&mut playing, &mut frames).unwrap();
        if !endpoint.notes.is_empty() {
            break;
        }
    }
    assert_eq!(endpoint.notes.len(), 1);
    assert_eq!(endpoint.notes[0].2.kind, Off);
}

#[test]
fn live_restart_keeps_an_active_instrument_with_an_unchanged_bypassed_peer() {
    let (mut editor, first) = fixture_at_rate(44_100, BeatTime::from_ratio(1, 32).unwrap());
    let active = editor.project().tracks()[0].id();
    let (peer, second) = add_second_synth(&mut editor);
    let device = editor
        .project()
        .track(peer)
        .unwrap()
        .instrument()
        .unwrap()
        .id();
    let toggle = || Command::from(hex_project::DeviceCommand::ToggleDeviceBypass { device });
    editor.execute(toggle()).unwrap();
    let prepare = |editor: &Editor, epoch| {
        let revision = prepare_instruments(editor, first, Some(second), true, epoch).unwrap();
        SessionPlayback::new(revision).unwrap()
    };
    let mut playing = prepare(&editor, 1);
    let mut deadline = None;
    playing.revision.arrangement().tracks()[0]
        .for_each_mutable_midi_span(0, 1, |span| deadline = Some(span.gate_end))
        .unwrap();
    playing.apply(SessionPlaybackCommand::Play).unwrap();
    let mut endpoint = MultiEndpoint {
        left: Some(first.device_id()),
        ..Default::default()
    };
    let mut frames = [[0.0; 2]; 128];
    endpoint.render(&mut playing, &mut frames).unwrap();
    assert_eq!(endpoint.notes.len(), 1);
    let onset = endpoint.notes.pop().unwrap();
    assert_eq!(onset.2.kind, On);
    editor
        .execute(Command::from(hex_project::TrackCommand::Gain {
            track: active,
            gain: 0.5,
        }))
        .unwrap();
    let candidate = |editor: &Editor, epoch| {
        let mut next = prepare(editor, epoch);
        next.request_live_restart();
        next
    };
    let mut next = candidate(&editor, 1);
    let mut changed_epoch = candidate(&editor, 2);
    editor.execute(toggle()).unwrap();
    let mut powered = candidate(&editor, 1);
    for invalid in [&mut changed_epoch, &mut powered] {
        assert!(
            invalid
                .preview_stream_handoff_with_scope(&mut playing, 128, None, &mut |_| Ok(()), true)
                .is_err()
        );
    }
    next.preview_stream_handoff_with_scope(&mut playing, 128, None, &mut |_| Ok(()), true)
        .unwrap();
    next.try_inherit_state_live_from(&mut playing).unwrap();
    assert_eq!(next.performance_frame(), 128);
    endpoint.render(&mut next, &mut frames).unwrap();
    assert_eq!(frames[127][0], 0.125);
    assert!(endpoint.notes.is_empty());
    let until_release = (deadline.unwrap() - next.performance_frame()) as usize;
    endpoint
        .render(&mut next, &mut vec![[0.0; 2]; until_release + 1])
        .unwrap();
    assert_eq!(endpoint.notes.len(), 1);
    let release = endpoint.notes[0];
    assert_eq!(release.0, onset.0);
    assert_eq!(release.1 + usize::from(release.2.frame), until_release);
    assert_eq!(release.2.kind, Off);
    assert_eq!(release.2.note_id, onset.2.note_id);
}

#[test]
fn live_duplicate_hosted_track_keeps_original_gate_and_accepts_solo() {
    duplicate_with_held_instrument(true);
}

#[test]
fn live_duplicate_native_track_keeps_hosted_gate_and_accepts_solo() {
    duplicate_with_held_instrument(false);
}

fn duplicate_with_held_instrument(hosted: bool) {
    let (mut editor, first) = fixture_at_rate(44_100, BeatTime::ONE);
    let original_track = editor.project().tracks()[0].id();
    let track = if hosted {
        original_track
    } else {
        let Created::Track(track) = editor
            .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
                name: "native".into(),
            }))
            .unwrap()
        else {
            panic!("track")
        };
        editor
            .execute(Command::from(
                hex_project::DeviceCommand::InsertInstrument {
                    track,
                    state: hex_devices::operator_state::OPERATOR_METADATA
                        .default_state()
                        .unwrap(),
                },
            ))
            .unwrap();
        let clip = editor.project().tracks()[0].midi_clips()[0].id();
        editor
            .execute(Command::from(hex_project::MidiCommand::CopyMidiClipTo {
                clip,
                track,
                start: BeatTime::ZERO,
            }))
            .unwrap();
        track
    };
    editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: crate::default_native_device_state(DeviceTypeId::from_static("hex.utility"))
                .unwrap(),
        }))
        .unwrap();
    let prepare_playback = |editor: &Editor, second| {
        use crate::native_device_resources::{PreparedDeviceResources, ResidentDeviceAssets};
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let resources = PreparedDeviceResources::prepare_on_control(
            &ResidentDeviceAssets::default(),
            editor.project(),
            1 << 20,
            &cancel,
        )
        .unwrap();
        let definition = InstrumentDefinition {
            identity: first,
            second,
            paired_move_timing: false,
            instrument_profile: true,
            epoch: 1,
        };
        let definitions: [&dyn NativeDeviceDefinition; 2] =
            [&definition, &hex_devices::utility::UTILITY_DEFINITION];
        let registry = NativeDeviceRegistry::new(&definitions).unwrap();
        let revision = PreparedRevision::prepare_with_device_resources_and_effect_registry(
            editor.project(),
            &std::collections::BTreeMap::new(),
            crate::PreparedDeviceResourcesInputs {
                sine_table: Arc::new(SineTable::new()),
                previous_session: None,
                transforms: &crate::audio_transform::AudioTransformPreparation::default(),
                resources: &resources,
                max_scan_frames: 128,
                cancel: &cancel,
            },
            &registry,
            None,
        )
        .unwrap();
        SessionPlayback::new_with_device_resources(Arc::new(revision), &resources).unwrap()
    };
    let mut playing = prepare_playback(&editor, None);
    playing.apply(SessionPlaybackCommand::Play).unwrap();
    let mut endpoint = MultiEndpoint::default();
    let mut block = [[0.; 2]; 128];
    endpoint.render(&mut playing, &mut block).unwrap();
    assert_eq!(endpoint.notes.len(), 1);
    let (original, _, onset) = endpoint.notes.remove(0);
    assert_eq!(onset.kind, On);
    editor
        .execute(Command::from(hex_project::TrackCommand::DuplicateTracks {
            tracks: hex_project::TrackSelectionIds::new(&[track]).unwrap(),
            without_clips: false,
        }))
        .unwrap();
    let copy = editor.project().tracks().last().unwrap().id();
    let device = editor.project().track(copy).unwrap().instrument().unwrap();
    let second = ProcessorInstanceIdentity::new(
        ProcessorChainOwner::Track(copy.value()),
        device.id().value(),
    )
    .unwrap();
    for solo in [false, true] {
        if solo {
            editor
                .execute(Command::from(hex_project::TrackCommand::ToggleSolo {
                    track: original_track,
                    exclusive: true,
                }))
                .unwrap();
        }
        let mut next = prepare_playback(&editor, hosted.then_some(second));
        let cursor = playing.performance_frame();
        let report = next.inherit_state_live(&mut playing, None).unwrap();
        assert!(!report.running_audio_restart);
        assert_eq!(next.performance_frame(), cursor);
        endpoint.render(&mut next, &mut block).unwrap();
        assert!(block.iter().all(|frame| *frame != [0.0; 2]));
        assert!(endpoint.notes.iter().all(|(id, _, _)| *id != original));
        playing = next;
    }
    endpoint.notes.clear();
    let end = editor
        .project()
        .tempo_map()
        .beat_to_frame(BeatTime::ONE)
        .unwrap();
    let remaining = (end - playing.performance_frame()) as usize;
    endpoint
        .render(&mut playing, &mut vec![[0.0; 2]; remaining + 1])
        .unwrap();
    let releases: Vec<_> = endpoint
        .notes
        .iter()
        .filter(|(id, _, _)| *id == original)
        .collect();
    assert_eq!(releases.len(), 1);
    let &(_, offset, off) = releases[0];
    assert_eq!((off.kind, off.note_id), (Off, onset.note_id));
    assert_eq!(offset + usize::from(off.frame), remaining);
}

#[test]
fn recorded_loop_drives_hosted_gates_with_its_own_expression_and_stop() {
    exercise_recorded_loop(false);
}

#[test]
fn crowded_recorded_loop_releases_the_hosted_gates_and_preserves_a_parallel_track() {
    exercise_recorded_loop(true);
}

fn exercise_recorded_loop(crowded: bool) {
    use crate::live_keyboard_runtime::{ComputerKeyboardInput, KeyboardActivationClock};
    use crate::midi_capture::{
        AcceptedMidiNote, MidiCaptureEvent as Event, MidiCaptureSource,
        replay::{Replay, Scheduled},
    };
    use crate::session_playback::RecordedTrackSource;
    struct Take {
        track: u64,
        replay: Replay,
        end: u64,
    }
    impl RecordedTrackSource for Take {
        fn track(&self) -> u64 {
            self.track
        }
        fn is_instrument(&self) -> bool {
            true
        }
        fn render(&self, _: u64, _: &mut [Frame], _: &dyn crate::MidiTiming) {}
        fn midi_loop(&self) -> Option<Scheduled<'_>> {
            Some(Scheduled {
                serial: 3,
                replay: &self.replay,
                start_beat: 0,
                launch_frame: 64,
                launch_beat: self.end,
                stop_frame: 150,
            })
        }
    }
    let (mut editor, identity) = fixture();
    let track = editor.project().tracks()[0].id();
    let id = identity.device_id();
    let revision = if crowded {
        let (_, second) = add_second_synth(&mut editor);
        prepare_instruments(&editor, identity, Some(second), true, 1)
    } else {
        prepare(&editor, identity, true)
    };
    let revision = revision.unwrap();
    let latency = revision.arrangement().main_latency_frames() as usize;
    assert_eq!(latency, 19);
    let mut playback = SessionPlayback::new(revision).unwrap();
    let clock = Arc::new(KeyboardActivationClock::default());
    let input = Arc::new(
        ComputerKeyboardInput::with_output_activation(clock)
            .unwrap()
            .with_live_notes()
            .unwrap()
            .with_recording_support()
            .unwrap(),
    );
    playback
        .prepare_foreign_keyboard(track, Arc::clone(&input))
        .unwrap();
    let activation = input.begin_live_notes_activation_on_control().unwrap();
    let tempo = editor.project().tempo_map();
    let mut replay =
        Replay::prepare(tempo.clone(), None, hex_project::ResolvedInputGrid::off()).unwrap();
    for (frame, event) in [
        (
            0,
            Event::On {
                pitch: 64,
                velocity: 111,
            },
        ),
        (11, Event::Pressure { value: 91 }),
    ] {
        replay
            .record(
                AcceptedMidiNote {
                    source: MidiCaptureSource::Hardware {
                        activation,
                        channel: 3,
                    },
                    occurrence_id: 7,
                    performance_frame: frame,
                    event,
                },
                frame,
                false,
            )
            .unwrap();
    }
    if crowded {
        for occurrence_id in 8..73 {
            replay
                .record(
                    AcceptedMidiNote {
                        source: MidiCaptureSource::Hardware {
                            activation,
                            channel: 3,
                        },
                        occurrence_id,
                        performance_frame: 16,
                        event: Event::On {
                            pitch: 62,
                            velocity: 111,
                        },
                    },
                    16,
                    false,
                )
                .unwrap();
        }
    }
    let pressure = replay.voice_pressure();
    let take = Take {
        track: track.value(),
        replay,
        end: tempo.frame_to_beat(64).unwrap().raw(),
    };
    playback.apply(SessionPlaybackCommand::Play).unwrap();
    playback
        .apply(SessionPlaybackCommand::StopTrack {
            track,
            quantization: crate::LaunchQuantization::Immediate,
        })
        .unwrap();
    let mut endpoint = MultiEndpoint {
        left: Some(id),
        ..Default::default()
    };
    let mut events = Vec::new();
    for at in (0..192).step_by(16) {
        let mut observe = |_, _, _: &[Frame]| {};
        let mut tap = crate::ProjectOutputTap::new(&[], &mut observe)
            .unwrap()
            .with_recorded_source(&take);
        let mut block = [[0.; 2]; 16];
        playback
            .render_with_foreign_processors(&mut block, None, None, Some(&mut tap), &mut endpoint)
            .unwrap();
        if crowded {
            for (offset, frame) in block.iter().enumerate() {
                let sample = at + offset;
                let expected = if sample < latency { 0.0 } else { 0.25 };
                assert_eq!(frame[1], expected, "peer at {sample}");
            }
        }
        for (device, offset, n) in endpoint.notes.drain(..) {
            if device != id {
                continue;
            }
            assert_eq!(n.channel, 3);
            assert!(!n.is_live);
            if matches!(n.kind, On | Off | PolyPressure) {
                events.push((
                    at + offset + usize::from(n.frame),
                    n.kind,
                    n.value,
                    n.note_id.unwrap(),
                ));
            }
        }
    }
    assert_eq!(pressure.exceeded(), crowded);
    if crowded {
        for (start, stop) in [(64, 128), (128, 150)] {
            let onsets: Vec<_> = events
                .iter()
                .filter(|e| e.1 == On && (start..stop).contains(&e.0))
                .collect();
            assert_eq!(onsets.len(), 64);
            let ends: Vec<_> = events
                .iter()
                .filter(|e| e.1 == Off && e.0 == stop)
                .collect();
            assert_eq!(ends.len(), 64);
            for onset in onsets {
                assert_eq!(ends.iter().filter(|e| e.3 == onset.3).count(), 1);
            }
        }
        assert_eq!(events.iter().filter(|e| e.1 == Off).count(), 128);
        return;
    }
    assert_eq!(
        events
            .iter()
            .map(|&(at, kind, value, _)| (at, kind, value))
            .collect::<Vec<_>>(),
        [
            (64, On, 111),
            (75, PolyPressure, 91),
            (128, Off, 0),
            (128, On, 111),
            (139, PolyPressure, 91),
            (150, Off, 0)
        ]
    );
    assert_eq!(events[0].3, events[2].3);
    assert_eq!(events[3].3, events[5].3);
    assert_ne!(events[0].3, events[3].3);
}
