use super::*;
use crate::latency_fixture;
use hex_devices::SineTable;
use hex_engine::multi_output_routing::MultiOutputRouteTable;
use hex_engine::playback::Playback;
use hex_engine::{
    Audio, MediaPages, OutputCapture, OutputCaptureId, PlaybackCommand, PreparedRevision,
    SessionPlayback,
};
use hex_lattice::{
    DevicePreparationContext, NativeDeviceDefinition, NativeDeviceRegistry,
    PreparedProcessorFactory, ProcessorInstanceIdentity, StereoMatrix,
    foreign::{ForeignNote, ForeignProcessorNode, ForeignProcessors, PreparedForeignProcessor},
};
use hex_lattice_contract::{
    DeviceContractError, DeviceTypeId, ForeignParameterPoint, ForeignProcessorBinding,
    NativeDeviceMetadata, NativeDeviceState, ParameterDescriptor, ParameterId, ParameterValue,
};
use hex_project::{Command, Created, DeviceOutputDestination, Editor, Project};
use std::collections::BTreeMap;
use std::sync::Arc;

const EXPORT_VST3_MULTI: DeviceTypeId = hex_lattice_contract::VST3_DEVICE_TYPE_ID;

struct ExportMultiOutDef;

impl NativeDeviceMetadata for ExportMultiOutDef {
    fn type_id(&self) -> DeviceTypeId {
        EXPORT_VST3_MULTI
    }
    fn state_version(&self) -> u32 {
        1
    }
    fn descriptors(&self) -> &'static [ParameterDescriptor] {
        &[]
    }
    fn default_state(&self) -> Result<NativeDeviceState, DeviceContractError> {
        NativeDeviceState::new(EXPORT_VST3_MULTI, 1, vec![1])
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

impl NativeDeviceDefinition for ExportMultiOutDef {
    fn prepare_matrix(&self, _: &NativeDeviceState) -> Result<StereoMatrix, DeviceContractError> {
        Ok(StereoMatrix::identity())
    }
    fn prepare_instance_runtime_factory(
        &self,
        identity: ProcessorInstanceIdentity,
        _: &NativeDeviceState,
        _: &DevicePreparationContext<'_>,
    ) -> Result<Option<PreparedProcessorFactory>, DeviceContractError> {
        // Instrument latency = 4 frames; parallel track uses two 7-frame latency_fixtures
        // (14 frames total) so multi-output PDC alignment delay = 10 frames!
        let facts = PreparedForeignProcessor::new(4, 0, 4)?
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

/// Deterministic multi-output instrument emitting frame-indexed identifiable
/// stereo waveforms across buses 0..=3 so live render and offline export parity
/// are verified sample-for-sample.
struct DeterministicMultiOutForeign {
    device_id: u64,
    frame_cursor: usize,
}

impl DeterministicMultiOutForeign {
    fn new(device_id: u64) -> Self {
        Self {
            device_id,
            frame_cursor: 0,
        }
    }

    fn signal(bus: usize, frame: usize) -> Frame {
        // Instrument has 4-frame latency: musical frame 0 emerges at callback frame 4.
        if frame < 4 {
            return [0.0, 0.0];
        }
        let t = (frame - 4) as f32;
        match bus {
            0 => [0.125 + t * 0.001, -0.075 - t * 0.001], // Main / drums
            1 => [0.4 - t * 0.002, 0.2 + t * 0.001],      // Kick track
            2 => [0.95, -0.95],                           // Inactive snare (must never appear)
            3 => [-0.2 + t * 0.001, 0.3 - t * 0.001],     // Room return
            _ => [0.0, 0.0],
        }
    }
}

impl ForeignProcessors for DeterministicMultiOutForeign {
    fn process_segment(
        &mut self,
        _node: ForeignProcessorNode<'_>,
        _frame_offset: usize,
        _frames: &mut [[f32; 2]],
        _clock: Option<&dyn hex_lattice::NativeInstrumentClock>,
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
        _clock: Option<&dyn hex_lattice::NativeInstrumentClock>,
    ) -> Result<(), DeviceContractError> {
        if node.device_id != self.device_id {
            return Ok(());
        }
        for (i, out) in frames.iter_mut().enumerate() {
            *out = Self::signal(0, self.frame_cursor + i);
        }
        self.frame_cursor += frames.len();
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
        let start = self.frame_cursor.saturating_sub(dst.len());
        for (i, out) in dst.iter_mut().enumerate() {
            *out = Self::signal(bus_index, start + i);
        }
        Ok(true)
    }

    fn reject_callback(&mut self) {}
}

struct MultiOutBounceProvider {
    quantum: usize,
    table: MultiOutputRouteTable,
    fx: DeterministicMultiOutForeign,
    finished: bool,
}

impl MultiOutBounceProvider {
    fn new(device_id: u64, table: MultiOutputRouteTable, quantum: usize) -> Self {
        Self {
            quantum,
            table,
            fx: DeterministicMultiOutForeign::new(device_id),
            finished: false,
        }
    }
}

impl crate::ForeignBounceRenderer for MultiOutBounceProvider {
    fn max_block_frames(&self) -> usize {
        self.quantum
    }

    fn configure_playback(&mut self, playback: &mut SessionPlayback) -> Result<(), ExportError> {
        playback
            .install_multi_output_routes_on_control(&self.table)
            .map_err(ExportError::SessionRender)
    }

    fn render_block(
        &mut self,
        playback: &mut SessionPlayback,
        output: &mut [Frame],
        pages: Option<&mut dyn MediaPages>,
        _control: &ExportControl,
    ) -> Result<(), ExportError> {
        playback
            .render_with_foreign_processors(output, pages, None, None, &mut self.fx)
            .map_err(ExportError::SessionRender)
    }

    fn render_block_with_capture(
        &mut self,
        playback: &mut SessionPlayback,
        output: &mut [Frame],
        pages: Option<&mut dyn MediaPages>,
        capture: &mut OutputCapture<'_, '_>,
        _control: &ExportControl,
    ) -> Result<(), ExportError> {
        playback
            .render_with_foreign_processors_and_capture(output, pages, capture, &mut self.fx)
            .map_err(ExportError::SessionRender)
    }

    fn finish(&mut self, _: &ExportControl) -> Result<(), ExportError> {
        self.finished = true;
        Ok(())
    }
}

fn read_float32_wav(path: &std::path::Path) -> Vec<Frame> {
    let wav = std::fs::read(path).unwrap();
    wav[crate::FLOAT32_WAV_HEADER_BYTES as usize..]
        .chunks_exact(8)
        .map(|chunk| {
            [
                f32::from_le_bytes(chunk[0..4].try_into().unwrap()),
                f32::from_le_bytes(chunk[4..8].try_into().unwrap()),
            ]
        })
        .collect()
}

#[test]
fn foreign_export_multi_output_matches_live_render_across_main_captured_mix_stems_and_bounce() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let inst_state = NativeDeviceState::new(EXPORT_VST3_MULTI, 1, vec![1]).unwrap();
    let Created::Track(drums_track) = editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
            name: "drums".into(),
        }))
        .unwrap()
    else {
        panic!("drums");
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
        panic!("kick");
    };
    editor
        .execute(Command::from(hex_project::TrackCommand::SetTrackGains {
            gains: vec![(kick_track, 0.75)],
        }))
        .unwrap();

    let Created::Track(snare_track) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "snare".into(),
        }))
        .unwrap()
    else {
        panic!("snare");
    };

    let Created::ReturnTrack(room_return) = editor
        .execute(Command::from(hex_project::TrackCommand::AddReturnTrack {
            name: "room".into(),
        }))
        .unwrap()
    else {
        panic!("room");
    };
    editor
        .execute(Command::from(hex_project::TrackCommand::ReturnGain {
            return_track: room_return,
            gain: 0.5,
        }))
        .unwrap();

    // Parallel audio track with 2x 7-frame latency fixture = 14 frames total latency
    // (instrument latency = 4 => multi-output PDC delay = 10 frames!).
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
                source_frames: 64,
                playback_frames: 64,
                conversion_version: hex_project::IDENTITY_CONVERSION,
            },
        ))
        .unwrap()
    else {
        panic!("ref");
    };
    for _ in 0..2 {
        editor
            .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track: ref_track,
                before: None,
                state: latency_fixture::Definition.default_state().unwrap(),
            }))
            .unwrap();
    }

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

    let mut ref_audio = vec![[0.0_f32; 2]; 64];
    for (i, sample) in ref_audio.iter_mut().enumerate() {
        *sample = [0.05 + i as f32 * 0.0005, -0.05];
    }
    let defs: [&dyn NativeDeviceDefinition; 2] = [&ExportMultiOutDef, &latency_fixture::Definition];
    let registry = NativeDeviceRegistry::new(&defs).unwrap();
    let revision = Arc::new(
        PreparedRevision::prepare_with_effect_registry(
            editor.project(),
            &BTreeMap::from([(ref_asset, Audio::new(48_000, ref_audio).unwrap())]),
            Arc::new(SineTable::new()),
            None,
            &registry,
        )
        .unwrap(),
    );

    // Active buses: 0, 1, 3 (bus 2 inactive -> snare must remain exact silence).
    let table =
        MultiOutputRouteTable::from_project(editor.project(), &[(device.value(), &[0, 1, 3])])
            .unwrap();

    // 1. Live render via `Playback` (discarding main_output_latency_frames() = 14) + SessionPlayback capture.
    const EXPORT_FRAMES: usize = 32;
    let latency = revision.arrangement().main_latency_frames() as usize;
    assert_eq!(latency, 14);

    let mut live_playback =
        Playback::try_from_prepared_with_session(Arc::clone(&revision)).unwrap();
    live_playback
        .install_multi_output_routes_on_control(&table)
        .unwrap();
    assert_eq!(
        live_playback.multi_output_pdc_frames(device.value()),
        Some(10)
    );
    live_playback.apply(PlaybackCommand::Play);
    let mut live_fx = DeterministicMultiOutForeign::new(device.value());
    let mut live_full = vec![[0.0; 2]; latency + EXPORT_FRAMES];
    live_playback
        .render_with_foreign_processors(&mut live_full, None, None, None, &mut live_fx)
        .unwrap();
    let live_main = &live_full[latency..];

    let mut live_session = SessionPlayback::new(Arc::clone(&revision)).unwrap();
    live_session
        .install_multi_output_routes_on_control(&table)
        .unwrap();
    live_session
        .apply(hex_engine::SessionPlaybackCommand::Play)
        .unwrap();
    let capture_ids = [
        OutputCaptureId::Track(drums_track),
        OutputCaptureId::Track(kick_track),
        OutputCaptureId::Track(snare_track),
        OutputCaptureId::Return(room_return),
        OutputCaptureId::Track(ref_track),
    ];
    let plan = live_session
        .output_capture_plan(&capture_ids, latency + EXPORT_FRAMES)
        .unwrap();
    let mut cap_main = vec![[0.0; 2]; latency + EXPORT_FRAMES];
    let mut cap_storage = vec![vec![[0.0; 2]; latency + EXPORT_FRAMES]; 5];
    let mut cap_views: Vec<&mut [Frame]> = cap_storage.iter_mut().map(|b| &mut b[..]).collect();
    let mut live_cap_fx = DeterministicMultiOutForeign::new(device.value());
    {
        let mut capture = OutputCapture::new(&plan, &mut cap_views);
        live_session
            .render_with_foreign_processors_and_capture(
                &mut cap_main,
                None,
                &mut capture,
                &mut live_cap_fx,
            )
            .unwrap();
    }
    assert_eq!(&cap_main[latency..], live_main);

    let dir = crate::test_temp::TempDir::new("hex-multi-output-export-parity");

    // 2. Offline linear Main foreign export matches live Main bit-for-bit!
    let main_path = dir.join("main.wav");
    let mut main_provider = MultiOutBounceProvider::new(device.value(), table.clone(), 8);
    let report = render_linear_main_with_foreign(
        ForeignLinearExportSpec {
            path: &main_path,
            revision: Arc::clone(&revision),
            resources: None,
            start: 0,
            frames: EXPORT_FRAMES as u64,
            format: ExportFormat::Float32,
            control: &ExportControl::default(),
            publication: &Publication::CreateNew,
        },
        None,
        &mut main_provider,
    )
    .unwrap();
    assert!(main_provider.finished);
    assert_eq!(report.frames, EXPORT_FRAMES as u64);
    let exported_main = read_float32_wav(&main_path);
    assert_eq!(exported_main.as_slice(), live_main);

    // 3. Offline CapturedMix for Kick destination track matches live Kick capture bit-for-bit!
    // (Note: CapturedMix keeps causal timing without discarding `latency`, matching `cap_storage[1][..EXPORT_FRAMES]`!)
    let kick_path = dir.join("kick-solo.wav");
    let mut kick_provider = MultiOutBounceProvider::new(device.value(), table.clone(), 8);
    render_prepared_with_foreign(
        ExportJobSpec {
            path: &kick_path,
            revision: Arc::clone(&revision),
            resources: None,
            start: 0,
            frames: (latency + EXPORT_FRAMES) as u64,
            signal: ExportSignal::CapturedMix(vec![OutputCaptureId::Track(kick_track)]),
            format: ExportFormat::Float32,
            control: &ExportControl::default(),
            publication: &Publication::CreateNew,
        },
        None,
        &mut kick_provider,
    )
    .unwrap();
    assert!(kick_provider.finished);
    assert_eq!(read_float32_wav(&kick_path), cap_storage[1]);
    // Verify Kick stem is actually non-zero from frame `latency` onward and silent before `latency`.
    assert!(cap_storage[1][..latency].iter().all(|&f| f == [0.0, 0.0]));
    assert!(cap_storage[1][latency][0].abs() > 0.1);

    // 4. Offline Stems export for all 5 destinations matches live captures bit-for-bit,
    // including exact silence on inactive snare track!
    let stems_dir = dir.join("stems");
    let mut stem_provider = MultiOutBounceProvider::new(device.value(), table.clone(), 8);
    let stems = vec![
        crate::Stem {
            id: OutputCaptureId::Track(drums_track),
            name: "drums".into(),
        },
        crate::Stem {
            id: OutputCaptureId::Track(kick_track),
            name: "kick".into(),
        },
        crate::Stem {
            id: OutputCaptureId::Track(snare_track),
            name: "snare".into(),
        },
        crate::Stem {
            id: OutputCaptureId::Return(room_return),
            name: "room".into(),
        },
        crate::Stem {
            id: OutputCaptureId::Track(ref_track),
            name: "ref".into(),
        },
    ];
    render_prepared_with_foreign(
        ExportJobSpec {
            path: &stems_dir,
            revision: Arc::clone(&revision),
            resources: None,
            start: 0,
            frames: (latency + EXPORT_FRAMES) as u64,
            signal: ExportSignal::Stems(stems),
            format: ExportFormat::Float32,
            control: &ExportControl::default(),
            publication: &Publication::CreateNew,
        },
        None,
        &mut stem_provider,
    )
    .unwrap();
    assert!(stem_provider.finished);
    for (idx, name) in [
        format!("track-{}-drums.wav", drums_track.value()),
        format!("track-{}-kick.wav", kick_track.value()),
        format!("track-{}-snare.wav", snare_track.value()),
        format!("return-{}-room.wav", room_return.value()),
        format!("track-{}-ref.wav", ref_track.value()),
    ]
    .iter()
    .enumerate()
    {
        let stem_pcm = read_float32_wav(&stems_dir.join(name));
        assert_eq!(stem_pcm, cap_storage[idx], "stem mismatch for {name}");
    }
    assert!(cap_storage[2].iter().all(|&f| f == [0.0, 0.0]));

    // 5. Arrangement bounce (`render_arrangement_bounce_with_foreign`) also matches live Main bit-for-bit!
    let bounce_path = dir.join("bounce.wav");
    let mut bounce_provider = MultiOutBounceProvider::new(device.value(), table, 8);
    let bounce_report = crate::render_arrangement_bounce_with_foreign(
        crate::BounceSpec {
            path: &bounce_path,
            revision,
            resources: None,
            start: 0,
            frames: EXPORT_FRAMES as u64,
            include_tails: false,
            control: &ExportControl::default(),
        },
        None,
        &mut bounce_provider,
    )
    .unwrap();
    assert!(bounce_provider.finished);
    assert_eq!(bounce_report.frames, EXPORT_FRAMES as u64);
    assert_eq!(read_float32_wav(&bounce_path).as_slice(), live_main);
}
