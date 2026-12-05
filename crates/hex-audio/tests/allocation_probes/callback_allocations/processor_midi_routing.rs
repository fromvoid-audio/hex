use allocation_counter::measure;
use hex_engine::processor_midi_routing::{
    ProcessorMidiRouteTable, ProcessorMidiRouter, ProcessorMidiSource,
};
use hex_lattice::{
    NativeInstrumentClock, ProcessorChainOwner, foreign::ForeignNote, foreign::ForeignNoteKind,
    foreign::ForeignOutputEvents, foreign::ForeignProcessorNode, foreign::ForeignProcessors,
    foreign::PreparedForeignProcessor,
};
use hex_lattice_contract::{DeviceContractError, DeviceTypeId, NativeDeviceState};
use std::num::NonZeroU32;

struct EmittingForeignStub {
    emitted: ForeignOutputEvents,
}

impl ForeignProcessors for EmittingForeignStub {
    fn process_segment(
        &mut self,
        _node: ForeignProcessorNode<'_>,
        _frame_offset: usize,
        _frames: &mut [[f32; 2]],
        _clock: Option<&dyn NativeInstrumentClock>,
    ) -> Result<(), DeviceContractError> {
        Ok(())
    }

    fn drain_output_notes(
        &mut self,
        _node: ForeignProcessorNode<'_>,
        out: &mut ForeignOutputEvents,
    ) -> Result<usize, DeviceContractError> {
        let mut count = 0;
        for &note in self.emitted.as_slice() {
            if out.push(note) {
                count += 1;
            }
        }
        self.emitted.clear();
        Ok(count)
    }

    fn reject_callback(&mut self) {
        self.emitted.clear();
    }
}

#[test]
fn processor_midi_output_routing_allocates_nothing_on_callback() {
    let source = ProcessorMidiSource {
        track_id: 1,
        device_id: 77,
    };
    let table = ProcessorMidiRouteTable::default()
        .with_route(source, 2, true)
        .unwrap();
    let mut router = ProcessorMidiRouter::prepare(&table);
    let config = NativeDeviceState::new(DeviceTypeId::from_static("test.vst3"), 1, vec![]).unwrap();
    let prepared = PreparedForeignProcessor::new(64, 0, 128).unwrap();
    let node = ForeignProcessorNode {
        owner: ProcessorChainOwner::Track(1),
        device_id: 77,
        device_type: DeviceTypeId::from_static("test.vst3"),
        sample_rate: 48_000,
        configuration: &config,
        prepared,
        automation: None,
        bypassed: false,
        input_gain: 1.0,
        output_gain: 1.0,
    };
    let mut stub = EmittingForeignStub {
        emitted: ForeignOutputEvents::new(),
    };
    let mut out = ForeignOutputEvents::new();

    let alloc = measure(|| {
        stub.emitted.clear();
        assert!(stub.emitted.push(ForeignNote {
            frame: 8,
            channel: 0,
            pitch: 64,
            kind: ForeignNoteKind::On,
            value: 100,
            note_id: NonZeroU32::new(11),
            is_live: false,
        }));
        assert!(stub.emitted.push(ForeignNote {
            frame: 24,
            channel: 0,
            pitch: 64,
            kind: ForeignNoteKind::PolyPressure,
            value: 72,
            note_id: NonZeroU32::new(11),
            is_live: false,
        }));

        router.begin_block();
        let routed = router
            .collect_from_foreign(source, node, &mut stub, 64)
            .unwrap();
        assert_eq!(routed, 2);
        out.clear();
        assert_eq!(router.deliver_to_destination(2, &mut out).unwrap(), 2);
        assert_eq!(router.held_note_count(2), 1);

        out.clear();
        assert_eq!(
            router.flush_releases_for_destination(2, &mut out).unwrap(),
            1
        );
        assert_eq!(router.held_note_count(2), 0);
    });
    assert_eq!(alloc.count_total, 0);
    assert_eq!(alloc.bytes_total, 0);
    assert_eq!(alloc.count_current, 0);
    assert_eq!(alloc.bytes_current, 0);
}

#[test]
fn live_playback_processor_midi_routing_allocates_nothing_on_callback() {
    use hex_devices::SineTable;
    use hex_engine::playback::Playback;
    use hex_engine::{PlaybackCommand, PreparedRevision};
    use hex_lattice::{
        DevicePreparationContext, NativeDeviceDefinition, NativeDeviceRegistry,
        PreparedProcessorFactory, ProcessorInstanceIdentity, StereoMatrix,
    };
    use hex_lattice_contract::{
        ForeignProcessorBinding, NativeDeviceMetadata, ParameterDescriptor, ParameterId,
        ParameterValue,
    };
    use hex_project::{Command, Created, Editor, Project};
    use std::collections::BTreeMap;
    use std::sync::Arc;

    const PROBE_VST3: DeviceTypeId = DeviceTypeId::from_static("hex.vst3");

    struct ProbeVst3Def;
    impl NativeDeviceMetadata for ProbeVst3Def {
        fn type_id(&self) -> DeviceTypeId {
            PROBE_VST3
        }
        fn state_version(&self) -> u32 {
            1
        }
        fn descriptors(&self) -> &'static [ParameterDescriptor] {
            &[]
        }
        fn default_state(&self) -> Result<NativeDeviceState, DeviceContractError> {
            NativeDeviceState::new(PROBE_VST3, 1, vec![1])
        }
        fn migrate_state(
            &self,
            state: &NativeDeviceState,
        ) -> Result<NativeDeviceState, DeviceContractError> {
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
    impl NativeDeviceDefinition for ProbeVst3Def {
        fn prepare_matrix(
            &self,
            _: &NativeDeviceState,
        ) -> Result<StereoMatrix, DeviceContractError> {
            Ok(StereoMatrix::identity())
        }
        fn prepare_instance_runtime_factory(
            &self,
            identity: ProcessorInstanceIdentity,
            _: &NativeDeviceState,
            _: &DevicePreparationContext<'_>,
        ) -> Result<Option<PreparedProcessorFactory>, DeviceContractError> {
            let facts = PreparedForeignProcessor::new(8, 0, 8)?
                .with_binding(ForeignProcessorBinding {
                    root: 1,
                    instance: identity.device_id(),
                    graph: 1,
                    epoch: 1,
                })?
                .with_instrument_profile();
            Ok(Some(PreparedProcessorFactory::Foreign(facts)))
        }
    }

    struct LiveProbeEndpoint {
        source_device: u64,
        dest_device: u64,
        emit_frame: Option<usize>,
        pending_emit: ForeignOutputEvents,
        received: ForeignOutputEvents,
    }
    impl ForeignProcessors for LiveProbeEndpoint {
        fn process_segment(
            &mut self,
            _node: ForeignProcessorNode<'_>,
            _frame_offset: usize,
            _frames: &mut [[f32; 2]],
            _clock: Option<&dyn NativeInstrumentClock>,
        ) -> Result<(), DeviceContractError> {
            Ok(())
        }
        fn process_segment_with_notes(
            &mut self,
            node: ForeignProcessorNode<'_>,
            frame_offset: usize,
            _frames: &mut [[f32; 2]],
            _parameters: &[hex_lattice_contract::ForeignParameterPoint],
            notes: &[ForeignNote],
            _clock: Option<&dyn NativeInstrumentClock>,
        ) -> Result<(), DeviceContractError> {
            if node.device_id == self.dest_device {
                for &note in notes {
                    let _ = self.received.push(ForeignNote {
                        frame: frame_offset as u16,
                        ..note
                    });
                }
            }
            if node.device_id == self.source_device && self.emit_frame == Some(frame_offset) {
                self.emit_frame = None;
                let _ = self.pending_emit.push(ForeignNote {
                    frame: frame_offset as u16,
                    channel: 0,
                    pitch: 64,
                    kind: ForeignNoteKind::On,
                    value: 100,
                    note_id: NonZeroU32::new(11),
                    is_live: false,
                });
            }
            Ok(())
        }
        fn drain_output_notes(
            &mut self,
            node: ForeignProcessorNode<'_>,
            out: &mut ForeignOutputEvents,
        ) -> Result<usize, DeviceContractError> {
            if node.device_id != self.source_device {
                return Ok(0);
            }
            let mut count = 0;
            for &note in self.pending_emit.as_slice() {
                if out.push(note) {
                    count += 1;
                }
            }
            self.pending_emit.clear();
            Ok(count)
        }
        fn reject_callback(&mut self) {
            self.pending_emit.clear();
        }
    }

    // Prepare 2 tracks (destination at index 0, source at index 1) on control.
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let state = NativeDeviceState::new(PROBE_VST3, 1, vec![1]).unwrap();
    let Created::Track(dest_track) = editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
            name: "dest".into(),
        }))
        .unwrap()
    else {
        panic!("dest track");
    };
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertInstrument {
                track: dest_track,
                state: state.clone(),
            },
        ))
        .unwrap();
    let dest_device = editor
        .project()
        .track(dest_track)
        .unwrap()
        .instrument()
        .unwrap()
        .id()
        .value();

    let Created::Track(src_track) = editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
            name: "src".into(),
        }))
        .unwrap()
    else {
        panic!("src track");
    };
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertInstrument {
                track: src_track,
                state,
            },
        ))
        .unwrap();
    let src_device = editor
        .project()
        .track(src_track)
        .unwrap()
        .instrument()
        .unwrap()
        .id()
        .value();

    let def = ProbeVst3Def;
    let defs: [&dyn NativeDeviceDefinition; 1] = [&def];
    let registry = NativeDeviceRegistry::new(&defs).unwrap();
    let revision = Arc::new(
        PreparedRevision::prepare_with_effect_registry(
            editor.project(),
            &BTreeMap::new(),
            Arc::new(SineTable::new()),
            None,
            &registry,
        )
        .unwrap(),
    );
    let mut playback = Playback::try_from_prepared_with_session(revision).unwrap();
    let table = ProcessorMidiRouteTable::default()
        .with_route(
            ProcessorMidiSource {
                track_id: src_track.value(),
                device_id: src_device,
            },
            dest_track.value(),
            true,
        )
        .unwrap();
    playback
        .install_processor_midi_routes_on_control(&table)
        .unwrap();
    playback.apply(PlaybackCommand::Play);

    let mut endpoint = LiveProbeEndpoint {
        source_device: src_device,
        dest_device,
        emit_frame: None,
        pending_emit: ForeignOutputEvents::new(),
        received: ForeignOutputEvents::new(),
    };
    let mut warmup = [[0.0_f32; 2]; 16];
    playback
        .render_with_foreign_processors(&mut warmup, None, None, None, &mut endpoint)
        .unwrap();

    let mut block = [[0.0_f32; 2]; 32];
    let mut stop_block = [[0.0_f32; 2]; 4];
    endpoint.received.clear();
    endpoint.emit_frame = Some(8);

    let alloc = measure(|| {
        playback
            .render_with_foreign_processors(&mut block, None, None, None, &mut endpoint)
            .unwrap();
        assert_eq!(playback.processor_midi_held_note_count(dest_track), 1);

        playback.apply(PlaybackCommand::Stop);
        playback
            .render_with_foreign_processors(&mut stop_block, None, None, None, &mut endpoint)
            .unwrap();
        assert_eq!(playback.processor_midi_held_note_count(dest_track), 0);
    });

    assert_eq!(endpoint.received.len(), 2);
    assert_eq!(endpoint.received.as_slice()[0].frame, 8);
    assert_eq!(endpoint.received.as_slice()[0].kind, ForeignNoteKind::On);
    assert_eq!(endpoint.received.as_slice()[0].pitch, 64);
    assert_eq!(endpoint.received.as_slice()[1].frame, 0);
    assert_eq!(endpoint.received.as_slice()[1].kind, ForeignNoteKind::Off);
    assert_eq!(endpoint.received.as_slice()[1].pitch, 64);

    assert_eq!(alloc.count_total, 0);
    assert_eq!(alloc.bytes_total, 0);
    assert_eq!(alloc.count_current, 0);
    assert_eq!(alloc.bytes_current, 0);
}
