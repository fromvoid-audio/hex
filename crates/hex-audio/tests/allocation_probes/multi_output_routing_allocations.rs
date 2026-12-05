use allocation_counter::measure;
use hex_devices::SineTable;
use hex_engine::playback::Playback;
use hex_engine::{Audio, PlaybackCommand, PreparedRevision};
use hex_lattice::{
    DevicePreparationContext, NativeDeviceDefinition, NativeDeviceRegistry, NativeInstrumentClock,
    NativeProcessorRuntime, OutputTail, PreparedNativeProcessor, PreparedProcessorFactory,
    ProcessorInstanceIdentity, StereoMatrix,
    foreign::{ForeignNote, ForeignProcessorNode, ForeignProcessors, PreparedForeignProcessor},
};
use hex_lattice_contract::{
    DeviceContractError, DeviceTypeId, ForeignParameterPoint, ForeignProcessorBinding,
    NativeDeviceMetadata, NativeDeviceState, ParameterDescriptor, ParameterId, ParameterValue,
};
use hex_project::{Command, Created, DeviceOutputDestination, Editor, Project};
use std::any::Any;
use std::collections::BTreeMap;
use std::sync::Arc;

const PROBE_MULTI_OUT_VST3: DeviceTypeId = hex_lattice_contract::VST3_DEVICE_TYPE_ID;
const PROBE_DELAY16_FX: DeviceTypeId = DeviceTypeId::from_static("hex.probe.delay16");

struct ProbeMultiOutDef;

impl NativeDeviceMetadata for ProbeMultiOutDef {
    fn type_id(&self) -> DeviceTypeId {
        PROBE_MULTI_OUT_VST3
    }
    fn state_version(&self) -> u32 {
        1
    }
    fn descriptors(&self) -> &'static [ParameterDescriptor] {
        &[]
    }
    fn default_state(&self) -> Result<NativeDeviceState, DeviceContractError> {
        NativeDeviceState::new(PROBE_MULTI_OUT_VST3, 1, vec![1])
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

impl NativeDeviceDefinition for ProbeMultiOutDef {
    fn prepare_matrix(&self, _: &NativeDeviceState) -> Result<StereoMatrix, DeviceContractError> {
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

struct ProbeDelay16Def;

impl NativeDeviceMetadata for ProbeDelay16Def {
    fn type_id(&self) -> DeviceTypeId {
        PROBE_DELAY16_FX
    }
    fn state_version(&self) -> u32 {
        1
    }
    fn descriptors(&self) -> &'static [ParameterDescriptor] {
        &[]
    }
    fn default_state(&self) -> Result<NativeDeviceState, DeviceContractError> {
        NativeDeviceState::new(PROBE_DELAY16_FX, 1, vec![])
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

impl NativeDeviceDefinition for ProbeDelay16Def {
    fn prepare_matrix(&self, _: &NativeDeviceState) -> Result<StereoMatrix, DeviceContractError> {
        Ok(StereoMatrix::identity())
    }
    fn prepare_processor(
        &self,
        _: &NativeDeviceState,
        _: &DevicePreparationContext<'_>,
    ) -> Result<Option<Box<dyn PreparedNativeProcessor>>, DeviceContractError> {
        Ok(Some(Box::new(ProbeDelay16Prepared)))
    }
}

struct ProbeDelay16Prepared;

impl PreparedNativeProcessor for ProbeDelay16Prepared {
    fn runtime_version(&self) -> u32 {
        1
    }
    fn declared_runtime_bytes(&self) -> usize {
        std::mem::size_of::<ProbeDelay16Runtime>()
    }
    fn algorithmic_latency_frames(&self) -> Option<u32> {
        Some(16)
    }
    fn output_tail(&self) -> OutputTail {
        OutputTail::Finite { max_tail_frames: 0 }
    }
    fn create_runtime(&self) -> Box<dyn NativeProcessorRuntime> {
        Box::new(ProbeDelay16Runtime {
            ring: [[0.0; 2]; 16],
            cursor: 0,
        })
    }
}

struct ProbeDelay16Runtime {
    ring: [[f32; 2]; 16],
    cursor: usize,
}

impl NativeProcessorRuntime for ProbeDelay16Runtime {
    fn process_block(
        &mut self,
        frames: &mut [[f32; 2]],
        _resources: &dyn hex_lattice::DeviceResources,
    ) {
        for frame in frames {
            std::mem::swap(frame, &mut self.ring[self.cursor]);
            self.cursor = (self.cursor + 1) % 16;
        }
    }
    fn reset(&mut self) {
        self.ring.fill([0.0; 2]);
        self.cursor = 0;
    }
    fn is_quiescent(&self) -> bool {
        self.ring.iter().all(|f| *f == [0.0; 2])
    }
    fn can_copy_history_from(&self, old: &dyn NativeProcessorRuntime) -> bool {
        old.as_any().is::<Self>()
    }
    fn copy_history_from(&mut self, old: &dyn NativeProcessorRuntime) {
        if let Some(old) = old.as_any().downcast_ref::<Self>() {
            self.ring = old.ring;
            self.cursor = old.cursor;
        }
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

struct LiveMultiOutProbeEndpoint {
    device_id: u64,
    buses: [[f32; 2]; 4],
}

impl ForeignProcessors for LiveMultiOutProbeEndpoint {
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
        _frame_offset: usize,
        frames: &mut [[f32; 2]],
        _parameters: &[ForeignParameterPoint],
        _notes: &[ForeignNote],
        _clock: Option<&dyn NativeInstrumentClock>,
    ) -> Result<(), DeviceContractError> {
        if node.device_id == self.device_id {
            frames.fill(self.buses[0]);
        }
        Ok(())
    }

    fn read_auxiliary_output(
        &mut self,
        node: ForeignProcessorNode<'_>,
        bus_index: usize,
        _frame_offset: usize,
        dst: &mut [[f32; 2]],
    ) -> Result<bool, DeviceContractError> {
        if node.device_id != self.device_id || !(1..=3).contains(&bus_index) {
            return Ok(false);
        }
        dst.fill(self.buses[bus_index]);
        Ok(true)
    }

    fn reject_callback(&mut self) {}
}

#[test]
fn live_playback_multi_output_routing_allocates_nothing_on_callback() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let inst_state = NativeDeviceState::new(PROBE_MULTI_OUT_VST3, 1, vec![1]).unwrap();
    let Created::Track(drums_track) = editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
            name: "drums".into(),
        }))
        .unwrap()
    else {
        panic!("drums track");
    };
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertInstrument {
                track: drums_track,
                state: inst_state,
            },
        ))
        .unwrap();
    let device = editor
        .project()
        .track(drums_track)
        .unwrap()
        .instrument()
        .unwrap()
        .id();

    let Created::Track(kick_track) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "kick".into(),
        }))
        .unwrap()
    else {
        panic!("kick track");
    };
    editor
        .execute(Command::from(hex_project::TrackCommand::SetTrackGains {
            gains: vec![(kick_track, 0.5)],
        }))
        .unwrap();

    let Created::Track(snare_track) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "snare".into(),
        }))
        .unwrap()
    else {
        panic!("snare track");
    };

    let Created::ReturnTrack(room_return) = editor
        .execute(Command::from(hex_project::TrackCommand::AddReturnTrack {
            name: "room".into(),
        }))
        .unwrap()
    else {
        panic!("room return");
    };
    editor
        .execute(Command::from(hex_project::TrackCommand::ReturnGain {
            return_track: room_return,
            gain: 0.5,
        }))
        .unwrap();

    // Parallel 16-frame latency track forces non-zero PDC delay (8 frames) inside MultiOutputRouter!
    let Created::Imported {
        track: ref_track,
        asset: ref_asset,
        ..
    } = editor
        .execute(Command::from(
            hex_project::ClipCommand::ImportPreparedAudioTrack {
                name: "ref".into(),
                path: "ref.wav".into(),
                source_sample_rate: 48_000,
                source_frames: 128,
                playback_frames: 128,
                conversion_version: hex_project::IDENTITY_CONVERSION,
            },
        ))
        .unwrap()
    else {
        panic!("ref track");
    };
    editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track: ref_track,
            before: None,
            state: ProbeDelay16Def.default_state().unwrap(),
        }))
        .unwrap();

    for (bus_index, destination) in [
        (0, DeviceOutputDestination::Main),
        (1, DeviceOutputDestination::Track(kick_track)),
        (2, DeviceOutputDestination::Track(snare_track)),
        (3, DeviceOutputDestination::Return(room_return)),
    ] {
        editor
            .execute(Command::from(
                hex_project::RoutingCommand::SetDeviceOutputRoute {
                    device,
                    bus_index,
                    destination: Some(destination),
                },
            ))
            .unwrap();
    }

    let defs: [&dyn NativeDeviceDefinition; 2] = [&ProbeMultiOutDef, &ProbeDelay16Def];
    let registry = NativeDeviceRegistry::new(&defs).unwrap();
    let revision = Arc::new(
        PreparedRevision::prepare_with_effect_registry(
            editor.project(),
            &BTreeMap::from([(
                ref_asset,
                Audio::new(48_000, vec![[0.05, 0.05]; 128]).unwrap(),
            )]),
            Arc::new(SineTable::new()),
            None,
            &registry,
        )
        .unwrap(),
    );

    let mut playback = Playback::try_from_prepared_with_session(revision).unwrap();
    // Active buses 0, 1, 3; inactive bus 2 must stay isolated.
    playback
        .install_project_multi_output_routes_on_control(
            editor.project(),
            &[(device.value(), &[0, 1, 3])],
        )
        .unwrap();
    assert_eq!(playback.multi_output_pdc_frames(device.value()), Some(8));
    playback.apply(PlaybackCommand::Play);

    let mut endpoint = LiveMultiOutProbeEndpoint {
        device_id: device.value(),
        buses: [
            [0.1, -0.1], // Bus 0 -> Main
            [0.4, 0.2],  // Bus 1 -> Kick (gain 0.5 => [0.2, 0.1])
            [0.9, -0.9], // Bus 2 -> Snare (INACTIVE)
            [-0.2, 0.4], // Bus 3 -> Room (gain 0.5 => [-0.1, 0.2])
        ],
    };

    // Warm up past startup preroll (16 frames) into steady-state block routing.
    let mut warmup = [[0.0_f32; 2]; 24];
    playback
        .render_with_foreign_processors(&mut warmup, None, None, None, &mut endpoint)
        .unwrap();

    let mut block = [[0.0_f32; 2]; 32];
    let mut stop_block = [[0.0_f32; 2]; 8];
    let mut meter1_peak = 0.0_f32;
    let mut meter2_peak = 0.0_f32;
    let mut meter3_peak = 0.0_f32;
    let mut post_stop_peak = 1.0_f32;

    let alloc = measure(|| {
        playback
            .render_with_foreign_processors(&mut block, None, None, None, &mut endpoint)
            .unwrap();
        meter1_peak = playback
            .multi_output_bus_meter(device.value(), 1)
            .map_or(-1.0, |m| m.peak_left);
        meter2_peak = playback
            .multi_output_bus_meter(device.value(), 2)
            .map_or(-1.0, |m| m.peak_left);
        meter3_peak = playback
            .multi_output_bus_meter(device.value(), 3)
            .map_or(-1.0, |m| m.peak_right);

        playback.apply(PlaybackCommand::Stop);
        post_stop_peak = playback
            .multi_output_bus_meter(device.value(), 1)
            .map_or(-1.0, |m| m.peak_left);
        playback
            .render_with_foreign_processors(&mut stop_block, None, None, None, &mut endpoint)
            .unwrap();
    });

    // Expected steady-state Main:
    // L = 0.1 (bus0) + 0.2 (kick*0.5) - 0.1 (room*0.5) + 0.05 (ref) = 0.25
    // R = -0.1 (bus0) + 0.1 (kick*0.5) + 0.2 (room*0.5) + 0.05 (ref) = 0.25
    for frame in &block {
        assert!((frame[0] - 0.25).abs() < 1e-6, "unexpected L: {}", frame[0]);
        assert!((frame[1] - 0.25).abs() < 1e-6, "unexpected R: {}", frame[1]);
    }
    assert!((meter1_peak - 0.4).abs() < 1e-6);
    assert_eq!(meter2_peak, 0.0);
    assert!((meter3_peak - 0.4).abs() < 1e-6);
    assert_eq!(post_stop_peak, 0.0);

    assert_eq!(alloc.count_total, 0);
    assert_eq!(alloc.bytes_total, 0);
    assert_eq!(alloc.count_current, 0);
    assert_eq!(alloc.bytes_current, 0);
}
