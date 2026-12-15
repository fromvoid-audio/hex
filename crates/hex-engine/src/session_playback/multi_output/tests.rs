use super::*;
use crate::multi_output_routing::MultiOutputRouteTable;
use crate::playback::Playback;
use crate::{
    Audio, OutputCapture, OutputCaptureId, PlaybackCommand, PreparedRevision,
    SessionPlaybackCommand, SineTable,
};
use hex_lattice::{
    DevicePreparationContext, NativeDeviceDefinition, NativeDeviceRegistry, NativeProcessorRuntime,
    OutputTail, PreparedNativeProcessor, PreparedProcessorFactory, ProcessorInstanceIdentity,
    StereoMatrix, foreign::PreparedForeignProcessor,
};
use hex_lattice_contract::{
    DeviceContractError, DeviceTypeId, ForeignProcessorBinding, NativeDeviceMetadata,
    NativeDeviceState, ParameterDescriptor, ParameterId, ParameterValue,
};
use hex_project::{Command, Created, DeviceOutputDestination, Editor, Project};
use std::any::Any;
use std::collections::BTreeMap;
use std::sync::Arc;

const TEST_VST3_MULTI: DeviceTypeId = hex_lattice_contract::VST3_DEVICE_TYPE_ID;
const TEST_DELAY_FX: DeviceTypeId = DeviceTypeId::from_static("hex.test.delay16");

struct MultiOutInstrumentDef {
    quantum: u16,
    bridge_latency: u32,
}

impl NativeDeviceMetadata for MultiOutInstrumentDef {
    fn type_id(&self) -> DeviceTypeId {
        TEST_VST3_MULTI
    }
    fn state_version(&self) -> u32 {
        1
    }
    fn descriptors(&self) -> &'static [ParameterDescriptor] {
        &[]
    }
    fn default_state(&self) -> Result<NativeDeviceState, DeviceContractError> {
        NativeDeviceState::new(TEST_VST3_MULTI, 1, vec![1])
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

impl NativeDeviceDefinition for MultiOutInstrumentDef {
    fn prepare_matrix(&self, _: &NativeDeviceState) -> Result<StereoMatrix, DeviceContractError> {
        Ok(StereoMatrix::identity())
    }
    fn prepare_instance_runtime_factory(
        &self,
        identity: ProcessorInstanceIdentity,
        _: &NativeDeviceState,
        _: &DevicePreparationContext<'_>,
    ) -> Result<Option<PreparedProcessorFactory>, DeviceContractError> {
        let facts = PreparedForeignProcessor::new(self.quantum, 0, self.bridge_latency)?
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

struct Delay16Def;

impl NativeDeviceMetadata for Delay16Def {
    fn type_id(&self) -> DeviceTypeId {
        TEST_DELAY_FX
    }
    fn state_version(&self) -> u32 {
        1
    }
    fn descriptors(&self) -> &'static [ParameterDescriptor] {
        &[]
    }
    fn default_state(&self) -> Result<NativeDeviceState, DeviceContractError> {
        NativeDeviceState::new(TEST_DELAY_FX, 1, vec![])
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

impl NativeDeviceDefinition for Delay16Def {
    fn prepare_matrix(&self, _: &NativeDeviceState) -> Result<StereoMatrix, DeviceContractError> {
        Ok(StereoMatrix::identity())
    }
    fn prepare_processor(
        &self,
        _: &NativeDeviceState,
        _: &DevicePreparationContext<'_>,
    ) -> Result<Option<Box<dyn PreparedNativeProcessor>>, DeviceContractError> {
        Ok(Some(Box::new(Delay16Prepared)))
    }
}

struct Delay16Prepared;

impl PreparedNativeProcessor for Delay16Prepared {
    fn runtime_version(&self) -> u32 {
        1
    }
    fn declared_runtime_bytes(&self) -> usize {
        std::mem::size_of::<Delay16Runtime>()
    }
    fn algorithmic_latency_frames(&self) -> Option<u32> {
        Some(16)
    }
    fn output_tail(&self) -> OutputTail {
        OutputTail::Finite { max_tail_frames: 0 }
    }
    fn create_runtime(&self) -> Box<dyn NativeProcessorRuntime> {
        Box::new(Delay16Runtime {
            ring: [[0.0; 2]; 16],
            cursor: 0,
        })
    }
}

struct Delay16Runtime {
    ring: [[f32; 2]; 16],
    cursor: usize,
}

impl NativeProcessorRuntime for Delay16Runtime {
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

/// Deterministic multi-output VST3 instrument fixture emitting distinct stereo
/// signals on up to 4 buses (0 = main, 1 = kick, 2 = snare, 3 = room).
struct MultiOutEndpoint {
    device_id: u64,
    bus_signals: [Frame; 4],
    exposed_aux_mask: u32,
    /// Callback frames where the simulated bridge emits its signal.
    audible: std::ops::RangeInclusive<usize>,
    /// Counter of frames staged for `device_id`.
    staged_counter: usize,
    fail_aux_bus: Option<usize>,
}

impl MultiOutEndpoint {
    fn constant(device_id: u64, bus_signals: [Frame; 4]) -> Self {
        Self {
            device_id,
            bus_signals,
            exposed_aux_mask: (1 << 1) | (1 << 2) | (1 << 3),
            audible: 0..=usize::MAX,
            staged_counter: 0,
            fail_aux_bus: None,
        }
    }

    fn impulse_at(device_id: u64, frame: usize, bus_signals: [Frame; 4]) -> Self {
        Self {
            audible: frame..=frame,
            ..Self::constant(device_id, bus_signals)
        }
    }

    fn sample_for(&self, bus: usize, absolute_frame: usize) -> Frame {
        if self.audible.contains(&absolute_frame) {
            self.bus_signals[bus]
        } else {
            [0.0, 0.0]
        }
    }
}

impl ForeignProcessors for MultiOutEndpoint {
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
        if node.device_id != self.device_id {
            return Ok(());
        }
        for (i, frame) in frames.iter_mut().enumerate() {
            *frame = self.sample_for(0, self.staged_counter + i);
        }
        self.staged_counter += frames.len();
        Ok(())
    }

    fn read_auxiliary_output(
        &mut self,
        node: ForeignProcessorNode<'_>,
        bus_index: usize,
        _frame_offset: usize,
        dst: &mut [[f32; 2]],
    ) -> Result<bool, DeviceContractError> {
        if node.device_id != self.device_id {
            return Ok(false);
        }
        if self.fail_aux_bus == Some(bus_index) {
            return Err(DeviceContractError::ForeignProcessingFailed);
        }
        if bus_index == 0 || bus_index >= self.bus_signals.len() {
            return Ok(false);
        }
        if (self.exposed_aux_mask & (1_u32 << bus_index)) == 0 {
            return Ok(false);
        }
        let start = self.staged_counter.saturating_sub(dst.len());
        for (i, frame) in dst.iter_mut().enumerate() {
            *frame = self.sample_for(bus_index, start + i);
        }
        Ok(true)
    }

    fn reject_callback(&mut self) {}
}

struct FixtureIds {
    drums_track: TrackId,
    kick_track: TrackId,
    snare_track: TrackId,
    room_return: ReturnId,
    device_id: hex_project::DeviceId,
}

fn build_multi_out_project(kick_gain: f32, room_gain: f32) -> (Editor, FixtureIds) {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let inst_state = NativeDeviceState::new(TEST_VST3_MULTI, 1, vec![1]).unwrap();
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
    let device_id = editor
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
            gains: vec![(kick_track, kick_gain)],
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
            gain: room_gain,
        }))
        .unwrap();

    editor
        .execute(Command::from(
            hex_project::RoutingCommand::SetDeviceOutputRoute {
                device: device_id,
                bus_index: 0,
                destination: Some(DeviceOutputDestination::Main),
            },
        ))
        .unwrap();
    editor
        .execute(Command::from(
            hex_project::RoutingCommand::SetDeviceOutputRoute {
                device: device_id,
                bus_index: 1,
                destination: Some(DeviceOutputDestination::Track(kick_track)),
            },
        ))
        .unwrap();
    editor
        .execute(Command::from(
            hex_project::RoutingCommand::SetDeviceOutputRoute {
                device: device_id,
                bus_index: 2,
                destination: Some(DeviceOutputDestination::Track(snare_track)),
            },
        ))
        .unwrap();
    editor
        .execute(Command::from(
            hex_project::RoutingCommand::SetDeviceOutputRoute {
                device: device_id,
                bus_index: 3,
                destination: Some(DeviceOutputDestination::Return(room_return)),
            },
        ))
        .unwrap();

    (
        editor,
        FixtureIds {
            drums_track,
            kick_track,
            snare_track,
            room_return,
            device_id,
        },
    )
}

fn assert_frame_eq(actual: Frame, expected: Frame, context: &str) {
    assert!(
        (actual[0] - expected[0]).abs() < 1e-6 && (actual[1] - expected[1]).abs() < 1e-6,
        "{context}: actual={actual:?} expected={expected:?}"
    );
}

#[test]
fn multi_output_live_routing_delivers_distinct_signals_with_meters_and_captures() {
    let (editor, ids) = build_multi_out_project(0.5, 0.5);
    let inst_def = MultiOutInstrumentDef {
        quantum: 8,
        bridge_latency: 8,
    };
    let defs: [&dyn NativeDeviceDefinition; 1] = [&inst_def];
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
    let mut session = SessionPlayback::new(revision).unwrap();
    // Bus 0, 1, 3 active; Bus 2 inactive (must NOT bleed into snare track or downmix to Main!).
    session
        .install_project_multi_output_routes_on_control(
            editor.project(),
            &[(ids.device_id.value(), &[0, 1, 3])],
        )
        .unwrap();
    assert_eq!(
        session.multi_output_pdc_frames(ids.device_id.value()),
        Some(0)
    );
    session.apply(SessionPlaybackCommand::Play).unwrap();

    let mut endpoint = MultiOutEndpoint::constant(
        ids.device_id.value(),
        [
            [0.1, -0.1], // Bus 0 -> Main (via drums track)
            [0.5, 0.25], // Bus 1 -> Kick track (gain 0.5 => [0.25, 0.125])
            [0.9, -0.9], // Bus 2 -> Snare track (INACTIVE => must be silent!)
            [-0.3, 0.4], // Bus 3 -> Room return (gain 0.5 => [-0.15, 0.2])
        ],
    );

    // The bridge owns its declared latency. No extra host PDC is applied here.
    endpoint.audible = inst_def.bridge_latency as usize..=usize::MAX;

    let capture_ids = [
        OutputCaptureId::Track(ids.drums_track),
        OutputCaptureId::Track(ids.kick_track),
        OutputCaptureId::Track(ids.snare_track),
        OutputCaptureId::Return(ids.room_return),
    ];
    let plan = session.output_capture_plan(&capture_ids, 32).unwrap();

    // Render 32 frames spanning startup preroll (frames 0..8, frame mode) AND
    // steady-state compensated block mode (frames 8..32).
    let mut main_out = [[0.0; 2]; 32];
    let mut cap_storage = vec![[[0.0; 2]; 32]; 4];
    let mut cap_views: Vec<&mut [Frame]> = cap_storage.iter_mut().map(|b| &mut b[..]).collect();
    {
        let mut capture = OutputCapture::new(&plan, &mut cap_views);
        session
            .render_with_foreign_processors_and_capture(
                &mut main_out,
                None,
                &mut capture,
                &mut endpoint,
            )
            .unwrap();
        assert_eq!(capture.valid_frames(), 32);
    }

    // Startup latency frames 0..8 are silent everywhere.
    for frame in 0..8 {
        assert_frame_eq(main_out[frame], [0.0, 0.0], "preroll main");
        for (idx, buf) in cap_storage.iter().enumerate() {
            assert_frame_eq(buf[frame], [0.0, 0.0], &format!("preroll cap {idx}"));
        }
    }

    // Frames 8..32 carry exact isolated destination signals and zero-doubled Main sum.
    let expected_drums = [0.1, -0.1];
    let expected_kick = [0.25, 0.125];
    let expected_snare = [0.0, 0.0];
    let expected_room = [-0.15, 0.2];
    let expected_main = [
        expected_drums[0] + expected_kick[0] + expected_room[0],
        expected_drums[1] + expected_kick[1] + expected_room[1],
    ];
    for frame in 8..32 {
        assert_frame_eq(cap_storage[0][frame], expected_drums, "drums capture");
        assert_frame_eq(cap_storage[1][frame], expected_kick, "kick capture");
        assert_frame_eq(
            cap_storage[2][frame],
            expected_snare,
            "inactive snare capture",
        );
        assert_frame_eq(cap_storage[3][frame], expected_room, "room capture");
        assert_frame_eq(main_out[frame], expected_main, "main sum");
    }

    // Verify per-bus peak meters (inactive bus 2 strictly 0.0).
    let m0 = session
        .multi_output_bus_meter(ids.device_id.value(), 0)
        .unwrap();
    let m1 = session
        .multi_output_bus_meter(ids.device_id.value(), 1)
        .unwrap();
    let m2 = session
        .multi_output_bus_meter(ids.device_id.value(), 2)
        .unwrap();
    let m3 = session
        .multi_output_bus_meter(ids.device_id.value(), 3)
        .unwrap();
    assert!((m0.peak_left - 0.1).abs() < 1e-6 && (m0.peak_right - 0.1).abs() < 1e-6);
    assert!((m1.peak_left - 0.5).abs() < 1e-6 && (m1.peak_right - 0.25).abs() < 1e-6);
    assert_eq!(m2.peak_left, 0.0);
    assert_eq!(m2.peak_right, 0.0);
    assert!((m3.peak_left - 0.3).abs() < 1e-6 && (m3.peak_right - 0.4).abs() < 1e-6);
}

#[test]
fn multi_output_inactive_removed_and_renamed_bus_isolation_preserves_siblings() {
    let (editor, ids) = build_multi_out_project(1.0, 1.0);
    let inst_def = MultiOutInstrumentDef {
        quantum: 8,
        bridge_latency: 8,
    };
    let defs: [&dyn NativeDeviceDefinition; 1] = [&inst_def];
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

    // 1. After restart where bus 1 disappears and bus 2 is unrouted/inactive,
    // bus 3 keeps its exact route to room_return without index shift or downmix.
    let mut session = SessionPlayback::new(Arc::clone(&revision)).unwrap();
    let table =
        MultiOutputRouteTable::from_project(editor.project(), &[(ids.device_id.value(), &[0, 3])])
            .unwrap();
    session
        .install_multi_output_routes_on_control(&table)
        .unwrap();
    session.apply(SessionPlaybackCommand::Play).unwrap();

    let mut endpoint = MultiOutEndpoint::constant(
        ids.device_id.value(),
        [[0.1, 0.1], [0.7, -0.7], [0.8, -0.8], [0.3, -0.2]],
    );
    let capture_ids = [
        OutputCaptureId::Track(ids.drums_track),
        OutputCaptureId::Track(ids.kick_track),
        OutputCaptureId::Track(ids.snare_track),
        OutputCaptureId::Return(ids.room_return),
    ];
    let plan = session.output_capture_plan(&capture_ids, 24).unwrap();
    let mut main_out = [[0.0; 2]; 24];
    let mut cap_storage = vec![[[0.0; 2]; 24]; 4];
    let mut cap_views: Vec<&mut [Frame]> = cap_storage.iter_mut().map(|b| &mut b[..]).collect();
    {
        let mut capture = OutputCapture::new(&plan, &mut cap_views);
        session
            .render_with_foreign_processors_and_capture(
                &mut main_out,
                None,
                &mut capture,
                &mut endpoint,
            )
            .unwrap();
    }
    for frame in 8..24 {
        assert_frame_eq(cap_storage[0][frame], [0.1, 0.1], "bus 0 drums");
        assert_frame_eq(cap_storage[1][frame], [0.0, 0.0], "removed bus 1 silent");
        assert_frame_eq(cap_storage[2][frame], [0.0, 0.0], "inactive bus 2 silent");
        assert_frame_eq(cap_storage[3][frame], [0.3, -0.2], "sibling bus 3 anchored");
        assert_frame_eq(main_out[frame], [0.4, -0.1], "no downmix from bus 1/2");
    }

    // 2. Runtime endpoint stops exposing bus 1 (returns Ok(false)) while bus 0 & 3 stay active.
    let mut session2 = SessionPlayback::new(Arc::clone(&revision)).unwrap();
    session2
        .install_project_multi_output_routes_on_control(
            editor.project(),
            &[(ids.device_id.value(), &[0, 1, 3])],
        )
        .unwrap();
    session2.apply(SessionPlaybackCommand::Play).unwrap();
    let mut endpoint2 = MultiOutEndpoint::constant(
        ids.device_id.value(),
        [[0.15, 0.05], [0.75, -0.75], [0.85, -0.85], [0.25, -0.35]],
    );
    endpoint2.exposed_aux_mask = 1 << 3; // Only bus 3 exposed at runtime; bus 1 returns Ok(false).
    let plan2 = session2.output_capture_plan(&capture_ids, 24).unwrap();
    let mut main_out2 = [[0.0; 2]; 24];
    let mut cap_storage2 = vec![[[0.0; 2]; 24]; 4];
    let mut cap_views2: Vec<&mut [Frame]> = cap_storage2.iter_mut().map(|b| &mut b[..]).collect();
    {
        let mut capture = OutputCapture::new(&plan2, &mut cap_views2);
        session2
            .render_with_foreign_processors_and_capture(
                &mut main_out2,
                None,
                &mut capture,
                &mut endpoint2,
            )
            .unwrap();
    }
    for frame in 8..24 {
        assert_frame_eq(cap_storage2[0][frame], [0.15, 0.05], "bus 0");
        assert_frame_eq(cap_storage2[1][frame], [0.0, 0.0], "runtime absent bus 1");
        assert_frame_eq(cap_storage2[3][frame], [0.25, -0.35], "bus 3 unaffected");
        assert_frame_eq(main_out2[frame], [0.4, -0.3], "main without bus 1");
    }

    // 3. Deactivating Bus 0 explicitly suppresses Bus 0 on the source track while
    // keeping Bus 1 and Bus 3 routed cleanly!
    let mut session3 = SessionPlayback::new(revision).unwrap();
    let table_no_bus0 =
        MultiOutputRouteTable::from_project(editor.project(), &[(ids.device_id.value(), &[1, 3])])
            .unwrap();
    session3
        .install_multi_output_routes_on_control(&table_no_bus0)
        .unwrap();
    session3.apply(SessionPlaybackCommand::Play).unwrap();
    let mut endpoint3 = MultiOutEndpoint::constant(
        ids.device_id.value(),
        [[0.9, -0.9], [0.2, 0.1], [0.8, 0.8], [0.05, -0.05]],
    );
    let plan3 = session3.output_capture_plan(&capture_ids, 24).unwrap();
    let mut main_out3 = [[0.0; 2]; 24];
    let mut cap_storage3 = vec![[[0.0; 2]; 24]; 4];
    let mut cap_views3: Vec<&mut [Frame]> = cap_storage3.iter_mut().map(|b| &mut b[..]).collect();
    {
        let mut capture = OutputCapture::new(&plan3, &mut cap_views3);
        session3
            .render_with_foreign_processors_and_capture(
                &mut main_out3,
                None,
                &mut capture,
                &mut endpoint3,
            )
            .unwrap();
    }
    for frame in 8..24 {
        assert_frame_eq(
            cap_storage3[0][frame],
            [0.0, 0.0],
            "deactivated bus 0 silent",
        );
        assert_frame_eq(cap_storage3[1][frame], [0.2, 0.1], "bus 1 active");
        assert_frame_eq(cap_storage3[3][frame], [0.05, -0.05], "bus 3 active");
        assert_frame_eq(main_out3[frame], [0.25, 0.05], "main without bus 0");
    }
}

#[test]
fn multi_output_pdc_alignment_across_parallel_tracks_and_block_boundaries() {
    let (mut editor, ids) = build_multi_out_project(1.0, 1.0);
    // Add a parallel audio track with a 16-frame latency effect (`main_input_arrival = 16`,
    // instrument latency = 8 => multi-output PDC delay = 8 frames!).
    let Created::Imported {
        track: ref_track,
        asset: ref_asset,
        ..
    } = editor
        .execute(Command::from(
            hex_project::ClipCommand::ImportPreparedAudioTrack {
                name: "parallel-ref".into(),
                path: "ref.wav".into(),
                source_sample_rate: 48_000,
                source_frames: 64,
                playback_frames: 64,
                conversion_version: hex_project::IDENTITY_CONVERSION,
            },
        ))
        .unwrap()
    else {
        panic!("import ref");
    };
    editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track: ref_track,
            before: None,
            state: Delay16Def.default_state().unwrap(),
        }))
        .unwrap();

    // Audio clip impulse at musical frame 0 -> exits 16-frame effect at callback frame 16.
    let mut ref_pcm = vec![[0.0_f32; 2]; 64];
    ref_pcm[0] = [0.1, 0.1];
    let inst_def = MultiOutInstrumentDef {
        quantum: 8,
        bridge_latency: 8,
    };
    let delay_def = Delay16Def;
    let defs: [&dyn NativeDeviceDefinition; 2] = [&inst_def, &delay_def];
    let registry = NativeDeviceRegistry::new(&defs).unwrap();
    let revision = Arc::new(
        PreparedRevision::prepare_with_effect_registry(
            editor.project(),
            &BTreeMap::from([(ref_asset, Audio::new(48_000, ref_pcm).unwrap())]),
            Arc::new(SineTable::new()),
            None,
            &registry,
        )
        .unwrap(),
    );

    let mut session = SessionPlayback::new(revision).unwrap();
    session
        .install_project_multi_output_routes_on_control(
            editor.project(),
            &[(ids.device_id.value(), &[0, 1, 3])],
        )
        .unwrap();
    assert_eq!(
        session.multi_output_pdc_frames(ids.device_id.value()),
        Some(8)
    );
    session.apply(SessionPlaybackCommand::Play).unwrap();

    // Instrument has 8-frame latency: musical frame 0 emerges at callback frame 8
    // simultaneously on Bus 0, Bus 1, and Bus 3.
    let mut endpoint = MultiOutEndpoint::impulse_at(
        ids.device_id.value(),
        8,
        [[0.2, 0.2], [0.4, 0.4], [0.9, -0.9], [0.3, 0.3]],
    );

    let capture_ids = [
        OutputCaptureId::Track(ids.drums_track),
        OutputCaptureId::Track(ids.kick_track),
        OutputCaptureId::Return(ids.room_return),
        OutputCaptureId::Track(ref_track),
    ];
    let plan = session.output_capture_plan(&capture_ids, 48).unwrap();
    let mut main_out = [[0.0; 2]; 48];
    let mut cap_storage = vec![[[0.0; 2]; 48]; 4];
    let mut cap_views: Vec<&mut [Frame]> = cap_storage.iter_mut().map(|b| &mut b[..]).collect();
    {
        let mut capture = OutputCapture::new(&plan, &mut cap_views);
        session
            .render_with_foreign_processors_and_capture(
                &mut main_out,
                None,
                &mut capture,
                &mut endpoint,
            )
            .unwrap();
    }

    // Every single path (Bus 0, Bus 1 -> Kick, Bus 3 -> Room, AND parallel 16-frame ref track)
    // must land at EXACTLY callback frame 16 with zero phase offset!
    for frame in 0..48 {
        if frame == 16 {
            assert_frame_eq(cap_storage[0][frame], [0.2, 0.2], "pdc drums @16");
            assert_frame_eq(cap_storage[1][frame], [0.4, 0.4], "pdc kick @16");
            assert_frame_eq(cap_storage[2][frame], [0.3, 0.3], "pdc room @16");
            assert_frame_eq(cap_storage[3][frame], [0.1, 0.1], "pdc ref @16");
            assert_frame_eq(main_out[frame], [1.0, 1.0], "pdc aligned main @16");
        } else {
            assert_frame_eq(
                cap_storage[0][frame],
                [0.0, 0.0],
                &format!("drums @{frame}"),
            );
            assert_frame_eq(cap_storage[1][frame], [0.0, 0.0], &format!("kick @{frame}"));
            assert_frame_eq(cap_storage[2][frame], [0.0, 0.0], &format!("room @{frame}"));
            assert_frame_eq(cap_storage[3][frame], [0.0, 0.0], &format!("ref @{frame}"));
            assert_frame_eq(main_out[frame], [0.0, 0.0], &format!("main @{frame}"));
        }
    }
}

#[test]
fn multi_output_save_reopen_retains_identities_and_rollback_is_atomic() {
    let (editor, ids) = build_multi_out_project(0.5, 0.25);

    // Save/reopen canonical project snapshot + binary route table round-trip.
    let snapshot = editor.project().snapshot();
    let reopened = Project::from_snapshot(snapshot).unwrap();
    assert_eq!(
        reopened.device_output_routes(),
        editor.project().device_output_routes()
    );

    let table =
        MultiOutputRouteTable::from_project(&reopened, &[(ids.device_id.value(), &[0, 1, 3])])
            .unwrap();
    let encoded = table.encode_snapshot();
    let decoded = MultiOutputRouteTable::decode_snapshot(&encoded).unwrap();
    assert_eq!(decoded, table);

    let inst_def = MultiOutInstrumentDef {
        quantum: 8,
        bridge_latency: 8,
    };
    let defs: [&dyn NativeDeviceDefinition; 1] = [&inst_def];
    let registry = NativeDeviceRegistry::new(&defs).unwrap();
    let revision = Arc::new(
        PreparedRevision::prepare_with_effect_registry(
            &reopened,
            &BTreeMap::new(),
            Arc::new(SineTable::new()),
            None,
            &registry,
        )
        .unwrap(),
    );

    let mut playback = Playback::try_from_prepared_with_session(revision).unwrap();
    playback
        .install_multi_output_routes_on_control(&decoded)
        .unwrap();
    playback.apply(PlaybackCommand::Play);
    // Reject installing while playing.
    assert!(
        playback
            .install_multi_output_routes_on_control(&decoded)
            .is_err()
    );

    let mut endpoint = MultiOutEndpoint::constant(
        ids.device_id.value(),
        [[0.2, -0.2], [0.4, 0.2], [0.9, -0.9], [0.8, -0.4]],
    );
    let mut block1 = [[0.0; 2]; 16];
    playback
        .render_with_foreign_processors(&mut block1, None, None, None, &mut endpoint)
        .unwrap();
    // Main = 0.2 + 0.5*0.4 + 0.25*0.8 = 0.6 L; -0.2 + 0.5*0.2 + 0.25*(-0.4) = -0.2 R
    for &sample in &block1[8..16] {
        assert_frame_eq(sample, [0.6, -0.2], "reopened main");
    }
    let meter1_before = playback
        .multi_output_bus_meter(ids.device_id.value(), 1)
        .unwrap();
    assert!((meter1_before.peak_left - 0.4).abs() < 1e-6);

    // Fault during auxiliary read must fail cleanly and preserve committed meters.
    endpoint.fail_aux_bus = Some(3);
    let mut failed_block = [[0.5; 2]; 8];
    assert!(
        playback
            .render_with_foreign_processors(&mut failed_block, None, None, None, &mut endpoint)
            .is_err()
    );
    assert_eq!(failed_block, [[0.0; 2]; 8]);
    assert_eq!(
        playback.multi_output_bus_meter(ids.device_id.value(), 1),
        Some(meter1_before)
    );

    // Stop resets meters cleanly.
    playback.apply(PlaybackCommand::Stop);
    let meter1_after_stop = playback
        .multi_output_bus_meter(ids.device_id.value(), 1)
        .unwrap();
    assert_eq!(meter1_after_stop.peak_left, 0.0);
    assert_eq!(meter1_after_stop.peak_right, 0.0);
}
