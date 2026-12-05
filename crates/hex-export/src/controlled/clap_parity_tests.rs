//! Live prepared `Playback` vs offline `hex-export` WAV bounce parity tests
//! for admitted CLAP effects (`CLAP_DEVICE_TYPE_ID = "hex.clap"`, `#2532`).
use super::*;
use hex_devices::SineTable;
use hex_engine::{
    Audio, MediaPages, PlaybackCommand, PreparedRevision, SessionPlayback, playback::Playback,
};
use hex_lattice::{
    DevicePreparationContext, NativeDeviceDefinition, NativeDeviceRegistry, OutputTail,
    PreparedProcessorFactory, ProcessorInstanceIdentity, StereoMatrix,
    foreign::{ForeignProcessorNode, ForeignProcessors, PreparedForeignProcessor},
};
use hex_lattice_contract::{
    CLAP_DEVICE_TYPE_ID, DeviceContractError, DeviceTypeId, NativeDeviceMetadata,
    NativeDeviceState, ParameterDescriptor, ParameterId, ParameterValue,
};
use hex_project::{Command, Created, Editor, Project};
use std::{collections::BTreeMap, sync::Arc};

const HXCL_HEADER_BYTES: usize = 80;
const HXCL_PLATFORM_MACOS_ARM64: u8 = 1;
const HXCL_FLAG_STATE_PRESENT: u8 = 1;
const CLAP_PLUGIN_ID: &str = "org.hex.controlled.offline-gain";
const CLAP_PROFILE: &str = "clap-stereo-effect-v1";
const CLAP_EXEC_SHA256: [u8; 32] = [0x55; 32];
const CLAP_INFO_SHA256: [u8; 32] = [0x66; 32];

#[derive(Clone, Copy)]
struct ClapBounceConfig {
    gain: f32,
    processor_latency: u32,
    bridge_latency: u32,
}

impl ClapBounceConfig {
    fn encode_hxcl(self) -> NativeDeviceState {
        let mut chunk = [0u8; 12];
        chunk[0..4].copy_from_slice(&self.gain.to_le_bytes());
        chunk[4..8].copy_from_slice(&self.processor_latency.to_le_bytes());
        chunk[8..12].copy_from_slice(&self.bridge_latency.to_le_bytes());
        let mut payload = Vec::with_capacity(
            HXCL_HEADER_BYTES + CLAP_PLUGIN_ID.len() + CLAP_PROFILE.len() + chunk.len(),
        );
        payload.extend_from_slice(b"HXCL");
        payload.push(HXCL_PLATFORM_MACOS_ARM64);
        payload.push(HXCL_FLAG_STATE_PRESENT);
        payload.extend_from_slice(&[0, 0]);
        payload.extend_from_slice(&CLAP_EXEC_SHA256);
        payload.extend_from_slice(&CLAP_INFO_SHA256);
        payload.extend_from_slice(&(CLAP_PLUGIN_ID.len() as u16).to_le_bytes());
        payload.extend_from_slice(&(CLAP_PROFILE.len() as u16).to_le_bytes());
        payload.extend_from_slice(&(chunk.len() as u32).to_le_bytes());
        payload.extend_from_slice(CLAP_PLUGIN_ID.as_bytes());
        payload.extend_from_slice(CLAP_PROFILE.as_bytes());
        payload.extend_from_slice(&chunk);
        NativeDeviceState::new(CLAP_DEVICE_TYPE_ID, 1, payload).unwrap()
    }

    fn decode_hxcl(state: &NativeDeviceState) -> Result<Self, DeviceContractError> {
        if state.type_id() != CLAP_DEVICE_TYPE_ID {
            return Err(DeviceContractError::WrongDeviceType);
        }
        if state.state_version() != 1 {
            return Err(DeviceContractError::UnsupportedStateVersion);
        }
        let bytes = state.payload();
        let header = bytes
            .get(..HXCL_HEADER_BYTES)
            .ok_or(DeviceContractError::MalformedState)?;
        if header.get(..4) != Some(b"HXCL")
            || header[4] != HXCL_PLATFORM_MACOS_ARM64
            || header[5] != HXCL_FLAG_STATE_PRESENT
            || header[6..8] != [0, 0]
            || header[8..40] != CLAP_EXEC_SHA256
            || header[40..72] != CLAP_INFO_SHA256
        {
            return Err(DeviceContractError::MalformedState);
        }
        let id_len = usize::from(u16::from_le_bytes([header[72], header[73]]));
        let profile_len = usize::from(u16::from_le_bytes([header[74], header[75]]));
        let state_len =
            u32::from_le_bytes([header[76], header[77], header[78], header[79]]) as usize;
        let id_end = HXCL_HEADER_BYTES + id_len;
        let profile_end = id_end + profile_len;
        if bytes.len() != profile_end + state_len || state_len != 12 {
            return Err(DeviceContractError::MalformedState);
        }
        let chunk = &bytes[profile_end..];
        let gain = f32::from_le_bytes(chunk[0..4].try_into().unwrap());
        let processor_latency = u32::from_le_bytes(chunk[4..8].try_into().unwrap());
        let bridge_latency = u32::from_le_bytes(chunk[8..12].try_into().unwrap());
        if !gain.is_finite() || bridge_latency == 0 {
            return Err(DeviceContractError::MalformedState);
        }
        Ok(Self {
            gain,
            processor_latency,
            bridge_latency,
        })
    }
}

struct ClapBounceDefinition;

impl NativeDeviceMetadata for ClapBounceDefinition {
    fn type_id(&self) -> DeviceTypeId {
        CLAP_DEVICE_TYPE_ID
    }
    fn state_version(&self) -> u32 {
        1
    }
    fn descriptors(&self) -> &'static [ParameterDescriptor] {
        &[]
    }
    fn default_state(&self) -> Result<NativeDeviceState, DeviceContractError> {
        Ok(ClapBounceConfig {
            gain: 1.0,
            processor_latency: 0,
            bridge_latency: 4,
        }
        .encode_hxcl())
    }
    fn migrate_state(
        &self,
        state: &NativeDeviceState,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        ClapBounceConfig::decode_hxcl(state)?;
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

impl NativeDeviceDefinition for ClapBounceDefinition {
    fn prepare_matrix(
        &self,
        state: &NativeDeviceState,
    ) -> Result<StereoMatrix, DeviceContractError> {
        ClapBounceConfig::decode_hxcl(state)?;
        Ok(StereoMatrix::identity())
    }
    fn prepare_runtime_factory(
        &self,
        _: &NativeDeviceState,
        _: &DevicePreparationContext<'_>,
    ) -> Result<Option<PreparedProcessorFactory>, DeviceContractError> {
        Err(DeviceContractError::UnsupportedProcessingClass)
    }
    fn prepare_instance_runtime_factory(
        &self,
        identity: ProcessorInstanceIdentity,
        state: &NativeDeviceState,
        context: &DevicePreparationContext<'_>,
    ) -> Result<Option<PreparedProcessorFactory>, DeviceContractError> {
        if context.sample_rate != 48_000 {
            return Err(DeviceContractError::MalformedState);
        }
        let cfg = ClapBounceConfig::decode_hxcl(state)?;
        let prepared = PreparedForeignProcessor::new(8, cfg.processor_latency, cfg.bridge_latency)?
            .with_output_tail(OutputTail::Finite {
                max_tail_frames: u64::from(cfg.processor_latency + cfg.bridge_latency),
            })
            .with_binding(hex_lattice_contract::ForeignProcessorBinding {
                root: 1,
                instance: identity.device_id(),
                graph: 1,
                epoch: 1,
            })?;
        Ok(Some(PreparedProcessorFactory::Foreign(prepared)))
    }
}

struct DelayLine {
    ring: Vec<Frame>,
    cursor: usize,
}

struct ClapProcessors {
    lines: BTreeMap<u64, DelayLine>,
    fail_on_call: Option<usize>,
    calls: usize,
    rejections: usize,
}

impl ClapProcessors {
    fn new() -> Self {
        Self {
            lines: BTreeMap::new(),
            fail_on_call: None,
            calls: 0,
            rejections: 0,
        }
    }
}

impl ForeignProcessors for ClapProcessors {
    fn process_segment(
        &mut self,
        node: ForeignProcessorNode<'_>,
        _frame_offset: usize,
        frames: &mut [Frame],
        _clock: Option<&dyn hex_lattice::NativeInstrumentClock>,
    ) -> Result<(), DeviceContractError> {
        self.calls += 1;
        if self.fail_on_call == Some(self.calls) {
            return Err(DeviceContractError::ForeignProcessingFailed);
        }
        let cfg = ClapBounceConfig::decode_hxcl(node.configuration)?;
        let delay = node.prepared.total_latency_frames() as usize;
        let line = self
            .lines
            .entry(node.device_id)
            .or_insert_with(|| DelayLine {
                ring: vec![[0.0; 2]; delay.max(1)],
                cursor: 0,
            });
        for frame in frames {
            let mut wet = if node.bypassed {
                *frame
            } else {
                [
                    frame[0] * node.input_gain * cfg.gain * node.output_gain,
                    frame[1] * node.input_gain * cfg.gain * node.output_gain,
                ]
            };
            std::mem::swap(&mut wet, &mut line.ring[line.cursor]);
            line.cursor = (line.cursor + 1) % line.ring.len();
            *frame = wet;
        }
        Ok(())
    }

    fn reject_callback(&mut self) {
        self.rejections += 1;
    }
}

struct ClapBounceProvider {
    quantum: usize,
    processors: ClapProcessors,
    realtime_only: bool,
    fail_finish: bool,
    finished: bool,
}

impl ClapBounceProvider {
    fn new(quantum: usize) -> Self {
        Self {
            quantum,
            processors: ClapProcessors::new(),
            realtime_only: false,
            fail_finish: false,
            finished: false,
        }
    }
}

impl crate::ForeignBounceRenderer for ClapBounceProvider {
    fn max_block_frames(&self) -> usize {
        self.quantum
    }
    fn requires_realtime_fallback(&self) -> bool {
        self.realtime_only
    }
    fn render_block(
        &mut self,
        playback: &mut SessionPlayback,
        output: &mut [Frame],
        pages: Option<&mut dyn MediaPages>,
        _control: &ExportControl,
    ) -> Result<(), ExportError> {
        playback
            .render_with_foreign_processors(output, pages, None, None, &mut self.processors)
            .map_err(ExportError::SessionRender)
    }
    fn finish(&mut self, _: &ExportControl) -> Result<(), ExportError> {
        self.finished = true;
        if self.fail_finish {
            Err(ExportError::Invalid("clap offline bounce finish failed"))
        } else {
            Ok(())
        }
    }
}

fn read_float32_wav_frames(path: &std::path::Path) -> Vec<Frame> {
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

fn build_clap_project() -> (Project, BTreeMap<hex_project::AssetId, Audio>) {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let samples: Vec<Frame> = (0..96)
        .map(|i| {
            let x = (i + 1) as f32 / 96.0;
            [x * 0.75, -x * 0.5]
        })
        .collect();
    let Created::Imported { track, asset, .. } = editor
        .execute(Command::from(
            hex_project::ClipCommand::ImportPreparedAudioTrack {
                name: "clap-src".into(),
                path: "clap-src.wav".into(),
                source_sample_rate: 48_000,
                source_frames: samples.len() as u64,
                playback_frames: samples.len() as u64,
                conversion_version: hex_project::IDENTITY_CONVERSION,
            },
        ))
        .unwrap()
    else {
        panic!("import");
    };
    let Created::ReturnTrack(ret) = editor
        .execute(Command::from(hex_project::TrackCommand::AddReturnTrack {
            name: "clap-ret".into(),
        }))
        .unwrap()
    else {
        panic!("return");
    };
    editor
        .execute(Command::from(hex_project::TrackCommand::SetReturnSend {
            track,
            return_track: ret,
            gain: 0.25,
        }))
        .unwrap();

    // Admitted CLAP effect on Track (latency 3+4=7, gain 0.5, host input/output gain trims)
    // and a second CLAP effect on Return (latency 2+4=6, gain 0.5).
    let track_clap_state = ClapBounceConfig {
        gain: 0.5,
        processor_latency: 3,
        bridge_latency: 4,
    }
    .encode_hxcl()
    .with_input_gain_millidb(-600)
    .unwrap()
    .with_output_gain_millidb(300)
    .unwrap();
    editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: track_clap_state,
        }))
        .unwrap();

    let ret_clap_state = ClapBounceConfig {
        gain: 0.5,
        processor_latency: 2,
        bridge_latency: 4,
    }
    .encode_hxcl();
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertReturnDevice {
                return_track: ret,
                before: None,
                state: ret_clap_state,
            },
        ))
        .unwrap();

    let media = BTreeMap::from([(asset, Audio::new(48_000, samples).unwrap())]);
    (editor.project().clone(), media)
}

fn prepare_revision(
    project: &Project,
    media: &BTreeMap<hex_project::AssetId, Audio>,
) -> Arc<PreparedRevision> {
    let defs: [&dyn NativeDeviceDefinition; 1] = [&ClapBounceDefinition];
    let registry = NativeDeviceRegistry::new(&defs).unwrap();
    Arc::new(
        PreparedRevision::prepare_with_effect_registry(
            project,
            media,
            Arc::new(SineTable::new()),
            None,
            &registry,
        )
        .unwrap(),
    )
}

#[test]
fn clap_parity_live_playback_offline_wav_bounce_and_schema_139_reopen_are_bit_identical() {
    let (project, media) = build_clap_project();

    // Verify schema 139 save/reopen round-trip preserves exact CLAP HXCL state bytes.
    assert_eq!(
        hex_storage::schema_version_for(&project),
        hex_storage::CLAP_DEVICE_STATE_SCHEMA_VERSION
    );
    let encoded = hex_storage::encode(&project).unwrap();
    let reopened = hex_storage::decode(&encoded).unwrap();
    assert_eq!(reopened, project);

    let revision = prepare_revision(&project, &media);
    let reopened_revision = prepare_revision(&reopened, &media);
    let latency = revision.arrangement().main_latency_frames() as usize;
    assert_eq!(latency, 13, "track CLAP (7) + return CLAP (6) = 13 frames");

    let bounce_frames = 64usize;

    // 1. Live prepared `Playback` rendering (in 16-frame blocks, discarding Main latency).
    let mut live = Playback::try_from_prepared_with_session(Arc::clone(&revision)).unwrap();
    live.apply(PlaybackCommand::Play);
    let mut live_processors = ClapProcessors::new();
    let mut live_total: Vec<Frame> = vec![[0.0; 2]; bounce_frames + latency];
    for chunk in live_total.chunks_mut(16) {
        live.render_with_foreign_processors(chunk, None, None, None, &mut live_processors)
            .unwrap();
    }
    let live_pcm = &live_total[latency..];
    assert!(
        live_pcm.iter().any(|f| f[0] != 0.0 || f[1] != 0.0),
        "live CLAP playback must produce non-zero audio"
    );

    // 2. Offline `hex-export` WAV bounce (quantum = 8, different block size from live!).
    let dir = crate::test_temp::TempDir::new("hex-clap-parity");
    let wav_path = dir.join("clap-mix.wav");
    let mut provider = ClapBounceProvider::new(8);
    let report = render_linear_main_with_foreign(
        ForeignLinearExportSpec {
            path: &wav_path,
            revision: Arc::clone(&revision),
            resources: None,
            start: 0,
            frames: bounce_frames as u64,
            format: ExportFormat::Float32,
            control: &ExportControl::default(),
            publication: &Publication::CreateNew,
        },
        None,
        &mut provider,
    )
    .unwrap();
    assert!(provider.finished);
    assert_eq!(report.frames, bounce_frames as u64);
    let bounced_pcm = read_float32_wav_frames(&wav_path);
    assert_eq!(bounced_pcm.len(), bounce_frames);

    // 3. Offline `hex-export` WAV bounce of the schema-139 reopened project.
    let reopened_wav = dir.join("clap-reopened.wav");
    let mut reopened_provider = ClapBounceProvider::new(16);
    render_linear_main_with_foreign(
        ForeignLinearExportSpec {
            path: &reopened_wav,
            revision: reopened_revision,
            resources: None,
            start: 0,
            frames: bounce_frames as u64,
            format: ExportFormat::Float32,
            control: &ExportControl::default(),
            publication: &Publication::CreateNew,
        },
        None,
        &mut reopened_provider,
    )
    .unwrap();
    let reopened_pcm = read_float32_wav_frames(&reopened_wav);

    // Bit-for-bit PCM parity across live Playback, offline WAV bounce, and reopened bounce!
    for i in 0..bounce_frames {
        assert_eq!(
            [live_pcm[i][0].to_bits(), live_pcm[i][1].to_bits()],
            [bounced_pcm[i][0].to_bits(), bounced_pcm[i][1].to_bits()],
            "live vs offline WAV bounce diverged at frame {i}"
        );
        assert_eq!(
            [bounced_pcm[i][0].to_bits(), bounced_pcm[i][1].to_bits()],
            [reopened_pcm[i][0].to_bits(), reopened_pcm[i][1].to_bits()],
            "original vs schema-139 reopened bounce diverged at frame {i}"
        );
    }
}

#[test]
fn clap_parity_offline_export_refuses_provider_failure_without_publishing_corrupt_file() {
    let (project, media) = build_clap_project();
    let revision = prepare_revision(&project, &media);
    let dir = crate::test_temp::TempDir::new("hex-clap-fail");

    // 1. Mid-export provider crash (fails on 3rd process_segment call after initial blocks)
    //    must not overwrite an existing file or publish a corrupt WAV.
    let existing = dir.join("existing.wav");
    std::fs::write(&existing, b"preserved-original-wav").unwrap();
    let mut mid_crash = ClapBounceProvider::new(8);
    mid_crash.processors.fail_on_call = Some(3);
    let pub_existing = Publication::confirmed_save(&existing).unwrap();
    let err = render_linear_main_with_foreign(
        ForeignLinearExportSpec {
            path: &existing,
            revision: Arc::clone(&revision),
            resources: None,
            start: 0,
            frames: 48,
            format: ExportFormat::Float32,
            control: &ExportControl::default(),
            publication: &pub_existing,
        },
        None,
        &mut mid_crash,
    );
    assert!(err.is_err(), "mid-export CLAP crash must fail export");
    assert_eq!(
        std::fs::read(&existing).unwrap(),
        b"preserved-original-wav",
        "existing destination must remain untouched on mid-export failure"
    );

    // 2. New destination on mid-export crash leaves no published file behind.
    let fresh = dir.join("never-published.wav");
    let mut fresh_crash = ClapBounceProvider::new(8);
    fresh_crash.processors.fail_on_call = Some(2);
    assert!(
        render_linear_main_with_foreign(
            ForeignLinearExportSpec {
                path: &fresh,
                revision: Arc::clone(&revision),
                resources: None,
                start: 0,
                frames: 48,
                format: ExportFormat::Float32,
                control: &ExportControl::default(),
                publication: &Publication::CreateNew,
            },
            None,
            &mut fresh_crash,
        )
        .is_err()
    );
    assert!(
        !fresh.exists(),
        "failed CLAP bounce must not publish a corrupt WAV"
    );

    // 3. Finish failure before publication leaves no published file behind.
    let finish_fail_path = dir.join("finish-fail.wav");
    let mut finish_fail = ClapBounceProvider::new(8);
    finish_fail.fail_finish = true;
    assert!(
        render_linear_main_with_foreign(
            ForeignLinearExportSpec {
                path: &finish_fail_path,
                revision: Arc::clone(&revision),
                resources: None,
                start: 0,
                frames: 32,
                format: ExportFormat::Float32,
                control: &ExportControl::default(),
                publication: &Publication::CreateNew,
            },
            None,
            &mut finish_fail,
        )
        .is_err()
    );
    assert!(finish_fail.finished);
    assert!(!finish_fail_path.exists());

    // 4. Real-time fallback refusal before touching destination.
    let rt_path = dir.join("rt-only.wav");
    let mut rt_provider = ClapBounceProvider::new(8);
    rt_provider.realtime_only = true;
    assert!(
        render_linear_main_with_foreign(
            ForeignLinearExportSpec {
                path: &rt_path,
                revision: Arc::clone(&revision),
                resources: None,
                start: 0,
                frames: 32,
                format: ExportFormat::Float32,
                control: &ExportControl::default(),
                publication: &Publication::CreateNew,
            },
            None,
            &mut rt_provider,
        )
        .is_err()
    );
    assert_eq!(rt_provider.processors.calls, 0);
    assert!(!rt_path.exists());

    // 5. Ordinary non-foreign export path fails closed on a revision containing a CLAP effect.
    let no_foreign_path = dir.join("no-foreign.wav");
    assert!(
        render_prepared_with_policy(ExportJobSpec {
            path: &no_foreign_path,
            revision,
            resources: None,
            start: 0,
            frames: 32,
            signal: ExportSignal::Main,
            format: ExportFormat::Float32,
            control: &ExportControl::default(),
            publication: &Publication::CreateNew,
        })
        .is_err(),
        "non-foreign bounce must refuse admitted CLAP effect instead of ignoring it"
    );
    assert!(!no_foreign_path.exists());
}
