//! Offline CLAP effect (`CLAP_DEVICE_TYPE_ID = "hex.clap"`) engine preparation,
//! Arrangement/Session rendering, graph routing, partition invariance, and
//! fail-closed validation tests (`#2532`).
use crate::{
    Audio, Frame, LaunchQuantization, PreparedPlaybackObservation, PreparedRevision,
    SessionPlayback, SessionPlaybackCommand, SineTable,
    playback_observation::PreparedDeviceProcessing,
    signal_graph::validate_project_device_port_graph,
};
use hex_lattice::{
    DevicePreparationContext, NativeDeviceDefinition, NativeDeviceRegistry, OutputTail,
    PreparedProcessorFactory, ProcessorChainOwner, ProcessorInstanceIdentity, StereoMatrix,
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
const CLAP_EXEC_SHA256: [u8; 32] = [0x33; 32];
const CLAP_INFO_SHA256: [u8; 32] = [0x44; 32];

/// Opaque CLAP plugin state carried inside the `HXCL` v1 envelope.
#[derive(Clone, Copy, Debug, PartialEq)]
struct ClapEffectConfig {
    gain: f32,
    processor_latency: u32,
    bridge_latency: u32,
    /// Optional bounded tail decay factor applied to a 1-sample feedback tap
    /// for finite-tail tests (`0.0` = pure delay + gain).
    tail_feedback: f32,
    tail_frames: u64,
}

impl ClapEffectConfig {
    fn total_latency(self) -> u32 {
        self.processor_latency + self.bridge_latency
    }

    fn encode_chunk(self) -> [u8; 24] {
        let mut bytes = [0u8; 24];
        bytes[0..4].copy_from_slice(&self.gain.to_le_bytes());
        bytes[4..8].copy_from_slice(&self.processor_latency.to_le_bytes());
        bytes[8..12].copy_from_slice(&self.bridge_latency.to_le_bytes());
        bytes[12..16].copy_from_slice(&self.tail_feedback.to_le_bytes());
        bytes[16..24].copy_from_slice(&self.tail_frames.to_le_bytes());
        bytes
    }

    fn decode_chunk(bytes: &[u8]) -> Result<Self, DeviceContractError> {
        if bytes.len() != 24 {
            return Err(DeviceContractError::MalformedState);
        }
        let gain = f32::from_le_bytes(
            bytes[0..4]
                .try_into()
                .map_err(|_| DeviceContractError::MalformedState)?,
        );
        let processor_latency = u32::from_le_bytes(
            bytes[4..8]
                .try_into()
                .map_err(|_| DeviceContractError::MalformedState)?,
        );
        let bridge_latency = u32::from_le_bytes(
            bytes[8..12]
                .try_into()
                .map_err(|_| DeviceContractError::MalformedState)?,
        );
        let tail_feedback = f32::from_le_bytes(
            bytes[12..16]
                .try_into()
                .map_err(|_| DeviceContractError::MalformedState)?,
        );
        let tail_frames = u64::from_le_bytes(
            bytes[16..24]
                .try_into()
                .map_err(|_| DeviceContractError::MalformedState)?,
        );
        if !gain.is_finite()
            || !tail_feedback.is_finite()
            || !(0.0..1.0).contains(&tail_feedback)
            || bridge_latency == 0
        {
            return Err(DeviceContractError::MalformedState);
        }
        Ok(Self {
            gain,
            processor_latency,
            bridge_latency,
            tail_feedback,
            tail_frames,
        })
    }
}

/// Encode the exact `HXCL` v1 envelope layout specified by `hex-plugin-state::clap`.
fn encode_hxcl_state(config: ClapEffectConfig) -> NativeDeviceState {
    let chunk = config.encode_chunk();
    encode_raw_hxcl(
        1,
        HXCL_PLATFORM_MACOS_ARM64,
        HXCL_FLAG_STATE_PRESENT,
        CLAP_PLUGIN_ID,
        CLAP_PROFILE,
        &chunk,
    )
}

fn encode_raw_hxcl(
    state_version: u32,
    platform: u8,
    flags: u8,
    plugin_id: &str,
    profile: &str,
    chunk: &[u8],
) -> NativeDeviceState {
    let mut payload =
        Vec::with_capacity(HXCL_HEADER_BYTES + plugin_id.len() + profile.len() + chunk.len());
    payload.extend_from_slice(b"HXCL");
    payload.push(platform);
    payload.push(flags);
    payload.extend_from_slice(&[0, 0]);
    payload.extend_from_slice(&CLAP_EXEC_SHA256);
    payload.extend_from_slice(&CLAP_INFO_SHA256);
    payload.extend_from_slice(&(plugin_id.len() as u16).to_le_bytes());
    payload.extend_from_slice(&(profile.len() as u16).to_le_bytes());
    payload.extend_from_slice(&(chunk.len() as u32).to_le_bytes());
    payload.extend_from_slice(plugin_id.as_bytes());
    payload.extend_from_slice(profile.as_bytes());
    payload.extend_from_slice(chunk);
    NativeDeviceState::new(CLAP_DEVICE_TYPE_ID, state_version, payload).unwrap()
}

fn decode_hxcl_config(state: &NativeDeviceState) -> Result<ClapEffectConfig, DeviceContractError> {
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
    let state_len = u32::from_le_bytes([header[76], header[77], header[78], header[79]]) as usize;
    let id_end = HXCL_HEADER_BYTES + id_len;
    let profile_end = id_end + profile_len;
    let total = profile_end + state_len;
    if bytes.len() != total {
        return Err(DeviceContractError::MalformedState);
    }
    if &bytes[HXCL_HEADER_BYTES..id_end] != CLAP_PLUGIN_ID.as_bytes()
        || &bytes[id_end..profile_end] != CLAP_PROFILE.as_bytes()
    {
        return Err(DeviceContractError::MalformedState);
    }
    ClapEffectConfig::decode_chunk(&bytes[profile_end..])
}

#[derive(Clone, Copy)]
enum ClapRuntimeMode {
    Foreign { quantum: u16 },
    Unavailable,
    PoweredOff,
}

struct ClapOfflineDefinition {
    mode: ClapRuntimeMode,
}

impl ClapOfflineDefinition {
    fn foreign(quantum: u16) -> Self {
        Self {
            mode: ClapRuntimeMode::Foreign { quantum },
        }
    }
}

impl NativeDeviceMetadata for ClapOfflineDefinition {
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
        Ok(encode_hxcl_state(ClapEffectConfig {
            gain: 1.0,
            processor_latency: 0,
            bridge_latency: 4,
            tail_feedback: 0.0,
            tail_frames: 0,
        }))
    }
    fn migrate_state(
        &self,
        state: &NativeDeviceState,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        decode_hxcl_config(state)?;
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

impl NativeDeviceDefinition for ClapOfflineDefinition {
    fn prepare_matrix(
        &self,
        state: &NativeDeviceState,
    ) -> Result<StereoMatrix, DeviceContractError> {
        decode_hxcl_config(state)?;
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
        let cfg = decode_hxcl_config(state)?;
        match self.mode {
            ClapRuntimeMode::Unavailable => Ok(None),
            ClapRuntimeMode::PoweredOff => Ok(Some(PreparedProcessorFactory::PoweredOff)),
            ClapRuntimeMode::Foreign { quantum } => {
                let mut prepared = PreparedForeignProcessor::new(
                    quantum,
                    cfg.processor_latency,
                    cfg.bridge_latency,
                )?;
                if cfg.tail_frames > 0 {
                    prepared = prepared.with_output_tail(OutputTail::Finite {
                        max_tail_frames: cfg.tail_frames,
                    });
                }
                let prepared =
                    prepared.with_binding(hex_lattice_contract::ForeignProcessorBinding {
                        root: 1,
                        instance: identity.device_id(),
                        graph: 1,
                        epoch: 1,
                    })?;
                Ok(Some(PreparedProcessorFactory::Foreign(prepared)))
            }
        }
    }
}

struct ClapInstanceState {
    ring: Vec<Frame>,
    cursor: usize,
    tail_tap: Frame,
    remaining_tail: u64,
}

impl ClapInstanceState {
    fn new(delay: usize) -> Self {
        Self {
            ring: vec![[0.0; 2]; delay.max(1)],
            cursor: 0,
            tail_tap: [0.0; 2],
            remaining_tail: 0,
        }
    }
}

/// Deterministic multi-instance CLAP foreign processor oracle for tests.
struct ClapOracleHost {
    instances: BTreeMap<u64, ClapInstanceState>,
    call_order: Vec<(ProcessorChainOwner, u64)>,
    fail_on_call: Option<usize>,
    calls: usize,
    rejections: usize,
    revoked: bool,
}

impl ClapOracleHost {
    fn new() -> Self {
        Self {
            instances: BTreeMap::new(),
            call_order: Vec::new(),
            fail_on_call: None,
            calls: 0,
            rejections: 0,
            revoked: false,
        }
    }

    fn reset(&mut self) {
        self.instances.clear();
        self.call_order.clear();
        self.calls = 0;
        self.revoked = false;
    }
}

impl ForeignProcessors for ClapOracleHost {
    fn process_segment(
        &mut self,
        node: ForeignProcessorNode<'_>,
        _frame_offset: usize,
        frames: &mut [Frame],
        _clock: Option<&dyn hex_lattice::NativeInstrumentClock>,
    ) -> Result<(), DeviceContractError> {
        self.calls += 1;
        if self.revoked || self.fail_on_call == Some(self.calls) {
            return Err(DeviceContractError::ForeignProcessingFailed);
        }
        let cfg = decode_hxcl_config(node.configuration)?;
        let delay = node.prepared.total_latency_frames() as usize;
        assert_eq!(delay, cfg.total_latency() as usize);
        self.call_order.push((node.owner, node.device_id));

        let state = self
            .instances
            .entry(node.device_id)
            .or_insert_with(|| ClapInstanceState::new(delay));

        for frame in frames {
            let wet = if node.bypassed {
                *frame
            } else {
                let scaled = [
                    frame[0] * node.input_gain * cfg.gain,
                    frame[1] * node.input_gain * cfg.gain,
                ];
                if cfg.tail_feedback > 0.0 {
                    let has_input = scaled[0] != 0.0 || scaled[1] != 0.0;
                    if has_input {
                        state.remaining_tail = cfg.tail_frames;
                    }
                    let y = if has_input || state.remaining_tail > 0 {
                        if !has_input {
                            state.remaining_tail = state.remaining_tail.saturating_sub(1);
                        }
                        [
                            scaled[0] + state.tail_tap[0] * cfg.tail_feedback,
                            scaled[1] + state.tail_tap[1] * cfg.tail_feedback,
                        ]
                    } else {
                        [0.0, 0.0]
                    };
                    state.tail_tap = y;
                    [y[0] * node.output_gain, y[1] * node.output_gain]
                } else {
                    [scaled[0] * node.output_gain, scaled[1] * node.output_gain]
                }
            };
            let mut delayed = wet;
            std::mem::swap(&mut delayed, &mut state.ring[state.cursor]);
            state.cursor = (state.cursor + 1) % state.ring.len();
            *frame = delayed;
        }
        Ok(())
    }

    fn reject_callback(&mut self) {
        self.revoked = true;
        self.rejections += 1;
    }
}

fn import_audio_track(
    editor: &mut Editor,
    media: &mut BTreeMap<hex_project::AssetId, Audio>,
    name: &str,
    samples: Vec<Frame>,
) -> (hex_project::TrackId, hex_project::AssetId) {
    let frames = samples.len() as u64;
    let Created::Imported { track, asset, .. } = editor
        .execute(Command::from(
            hex_project::ClipCommand::ImportPreparedAudioTrack {
                name: name.into(),
                path: format!("{name}.wav").into(),
                source_sample_rate: 48_000,
                source_frames: frames,
                playback_frames: frames,
                conversion_version: hex_project::IDENTITY_CONVERSION,
            },
        ))
        .unwrap()
    else {
        panic!("expected imported audio track");
    };
    media.insert(asset, Audio::new(48_000, samples).unwrap());
    (track, asset)
}

fn prepare_clap_revision(
    project: &Project,
    media: &BTreeMap<hex_project::AssetId, Audio>,
    def: &ClapOfflineDefinition,
) -> Result<Arc<PreparedRevision>, crate::Invalid> {
    let defs: [&dyn NativeDeviceDefinition; 1] = [def];
    let registry = NativeDeviceRegistry::new(&defs).unwrap();
    PreparedRevision::prepare_with_effect_registry(
        project,
        media,
        Arc::new(SineTable::new()),
        None,
        &registry,
    )
    .map(Arc::new)
}

fn make_ramp(len: usize, scale_l: f32, scale_r: f32) -> Vec<Frame> {
    (0..len)
        .map(|i| {
            let x = (i + 1) as f32 / 64.0;
            [x * scale_l, x * scale_r]
        })
        .collect()
}

#[test]
fn clap_offline_arrangement_and_session_match_identity_gain_and_latency_oracles() {
    let def = ClapOfflineDefinition::foreign(8);
    let cases = [
        (
            "identity",
            ClapEffectConfig {
                gain: 1.0,
                processor_latency: 0,
                bridge_latency: 4,
                tail_feedback: 0.0,
                tail_frames: 0,
            },
        ),
        (
            "gain",
            ClapEffectConfig {
                gain: 0.5,
                processor_latency: 0,
                bridge_latency: 4,
                tail_feedback: 0.0,
                tail_frames: 0,
            },
        ),
        (
            "fixed_latency",
            ClapEffectConfig {
                gain: 0.25,
                processor_latency: 7,
                bridge_latency: 4,
                tail_feedback: 0.0,
                tail_frames: 0,
            },
        ),
    ];

    for (label, cfg) in cases {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        let mut media = BTreeMap::new();
        let arr_samples = make_ramp(64, 1.0, -0.5);
        let (track, arr_asset) =
            import_audio_track(&mut editor, &mut media, "arr", arr_samples.clone());

        editor
            .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track,
                before: None,
                state: encode_hxcl_state(cfg),
            }))
            .unwrap();

        // Also add a Session audio clip on the same track with distinct PCM.
        let Created::Scene(scene) = editor
            .execute(Command::from(hex_project::ClipCommand::AddScene {
                name: "s1".into(),
            }))
            .unwrap()
        else {
            panic!("scene");
        };
        let Created::SessionClip(session_clip) = editor
            .execute(Command::from(
                hex_project::ClipCommand::CreateSessionAudioClip {
                    track,
                    scene,
                    name: "sess".into(),
                    asset: arr_asset,
                    source_start: 16,
                    source_end: 48,
                },
            ))
            .unwrap()
        else {
            panic!("session clip");
        };

        let revision = prepare_clap_revision(editor.project(), &media, &def).unwrap();
        let total_latency = cfg.total_latency() as usize;
        assert_eq!(
            revision.arrangement().main_latency_frames() as usize,
            total_latency,
            "{label}: main latency"
        );

        // 1. Arrangement oracle check.
        let mut playback = SessionPlayback::new(Arc::clone(&revision)).unwrap();
        playback.apply(SessionPlaybackCommand::Play).unwrap();
        let mut host = ClapOracleHost::new();
        let mut out = vec![[0.0; 2]; 48 + total_latency];
        playback
            .render_with_foreign_processors(&mut out, None, None, None, &mut host)
            .unwrap();
        for (frame, sample) in out.iter().enumerate().take(total_latency) {
            assert_eq!(
                *sample,
                [0.0, 0.0],
                "{label}: leading latency frame {frame}"
            );
        }
        for i in 0..48 {
            let expected = [arr_samples[i][0] * cfg.gain, arr_samples[i][1] * cfg.gain];
            assert_eq!(
                out[i + total_latency],
                expected,
                "{label}: arrangement frame {i}"
            );
        }

        // 2. Session clip oracle check (launches immediately with Quantization::None).
        let mut session_pb = SessionPlayback::new(Arc::clone(&revision)).unwrap();
        session_pb.apply(SessionPlaybackCommand::Play).unwrap();
        session_pb
            .apply(SessionPlaybackCommand::LaunchClip {
                clip: session_clip,
                quantization: LaunchQuantization::Immediate,
            })
            .unwrap();
        let mut session_host = ClapOracleHost::new();
        let mut session_out = vec![[0.0; 2]; 32 + total_latency];
        session_pb
            .render_with_foreign_processors(&mut session_out, None, None, None, &mut session_host)
            .unwrap();
        for (frame, sample) in session_out.iter().enumerate().take(total_latency) {
            assert_eq!(
                *sample,
                [0.0, 0.0],
                "{label}: session leading latency frame {frame}"
            );
        }
        for i in 0..32 {
            let src = arr_samples[16 + i];
            let expected = [src[0] * cfg.gain, src[1] * cfg.gain];
            assert_eq!(
                session_out[i + total_latency],
                expected,
                "{label}: session frame {i}"
            );
        }
    }
}

#[test]
fn clap_offline_bypass_remove_undo_redo_and_snapshot_restore_parity() {
    let def = ClapOfflineDefinition::foreign(8);
    let cfg_a = ClapEffectConfig {
        gain: 0.5,
        processor_latency: 3,
        bridge_latency: 4,
        tail_feedback: 0.0,
        tail_frames: 0,
    };
    let cfg_b = ClapEffectConfig {
        gain: 0.25,
        processor_latency: 3,
        bridge_latency: 4,
        tail_feedback: 0.0,
        tail_frames: 0,
    };

    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let mut media = BTreeMap::new();
    let samples = make_ramp(48, 0.8, -0.4);
    let (track, _) = import_audio_track(&mut editor, &mut media, "src", samples.clone());

    let Created::Device(device) = editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: encode_hxcl_state(cfg_a),
        }))
        .unwrap()
    else {
        panic!("clap device");
    };

    let render = |project: &Project| -> Vec<Frame> {
        let rev = prepare_clap_revision(project, &media, &def).unwrap();
        let validated = validate_project_device_port_graph(project, rev.arrangement()).unwrap();
        assert!(!validated.topological_order.is_empty());
        let latency = rev.arrangement().main_latency_frames() as usize;
        let mut pb = SessionPlayback::new(rev).unwrap();
        pb.apply(SessionPlaybackCommand::Play).unwrap();
        let mut host = ClapOracleHost::new();
        let mut buf = vec![[0.0; 2]; 32 + latency];
        pb.render_with_foreign_processors(&mut buf, None, None, None, &mut host)
            .unwrap();
        buf[latency..].to_vec()
    };

    // Active wet render (gain 0.5).
    let wet_a = render(editor.project());
    for (i, frame) in wet_a.iter().enumerate() {
        assert_eq!(*frame, [samples[i][0] * 0.5, samples[i][1] * 0.5]);
    }

    // Replace HXCL state (gain 0.25) -> incremental preparation must fall back (`Ok(None)`).
    let prev_project = editor.project().clone();
    let prev_rev = prepare_clap_revision(&prev_project, &media, &def).unwrap();
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::ReplaceDeviceState {
                device,
                state: encode_hxcl_state(cfg_b),
            },
        ))
        .unwrap();
    assert!(
        PreparedRevision::try_prepare_incremental(&prev_project, editor.project(), &prev_rev)
            .unwrap()
            .is_none(),
        "CLAP state edits must fall back to full compilation with the foreign registry"
    );
    let wet_b = render(editor.project());
    for (i, frame) in wet_b.iter().enumerate() {
        assert_eq!(*frame, [samples[i][0] * 0.25, samples[i][1] * 0.25]);
    }

    // Snapshot save/reopen parity preserves HXCL state and rendered PCM bit-for-bit.
    let reopened = Project::from_snapshot(editor.project().snapshot()).unwrap();
    assert_eq!(render(&reopened), wet_b);

    // Undo state replace -> restores cfg_a PCM bit-for-bit.
    assert!(editor.undo());
    assert_eq!(render(editor.project()), wet_a);

    // Bypass CLAP effect -> dry PCM matches original input.
    editor
        .execute(Command::from(hex_project::DeviceCommand::SetDeviceBypass {
            device,
            bypassed: true,
        }))
        .unwrap();
    let bypassed_pcm = render(editor.project());
    assert_eq!(bypassed_pcm, samples[..32]);

    // Remove CLAP effect -> dry PCM matches original input without foreign processors.
    editor
        .execute(Command::from(hex_project::DeviceCommand::RemoveDevice(
            device,
        )))
        .unwrap();
    let dry_rev =
        PreparedRevision::prepare(editor.project(), &media, Arc::new(SineTable::new()), None)
            .unwrap();
    let mut dry_pb = SessionPlayback::new(Arc::new(dry_rev)).unwrap();
    dry_pb.apply(SessionPlaybackCommand::Play).unwrap();
    let mut dry_buf = vec![[0.0; 2]; 32];
    dry_pb.render(&mut dry_buf).unwrap();
    assert_eq!(dry_buf, samples[..32]);

    // Undo Remove + Undo Bypass -> restores active wet CLAP effect bit-for-bit.
    assert!(editor.undo());
    assert_eq!(render(editor.project()), bypassed_pcm);
    assert!(editor.undo());
    assert_eq!(render(editor.project()), wet_a);

    // Redo Bypass -> bypassed again.
    assert!(editor.redo());
    assert_eq!(render(editor.project()), bypassed_pcm);
}

#[test]
fn clap_offline_graph_ordering_fan_in_return_feeds_and_bounded_tails() {
    let def = ClapOfflineDefinition::foreign(8);
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let mut media = BTreeMap::new();

    // Two tracks with short 8-frame bursts so we can observe both aligned fan-in
    // and bounded tail drainage after the bursts end.
    let burst_a = vec![[0.8, 0.4]; 8];
    let burst_b = vec![[0.2, -0.6]; 8];
    let (track_a, _) = import_audio_track(&mut editor, &mut media, "a", burst_a.clone());
    let (_track_b, _) = import_audio_track(&mut editor, &mut media, "b", burst_b.clone());

    let Created::ReturnTrack(ret_a) = editor
        .execute(Command::from(hex_project::TrackCommand::AddReturnTrack {
            name: "ret-a".into(),
        }))
        .unwrap()
    else {
        panic!("ret_a");
    };
    let Created::ReturnTrack(ret_b) = editor
        .execute(Command::from(hex_project::TrackCommand::AddReturnTrack {
            name: "ret-b".into(),
        }))
        .unwrap()
    else {
        panic!("ret_b");
    };

    // Route: track_a -> ret_a (send 0.5), ret_a -> ret_b (feed 0.5),
    // and both tracks + both returns fan into Main.
    editor
        .execute(Command::from(hex_project::TrackCommand::SetReturnSend {
            track: track_a,
            return_track: ret_a,
            gain: 0.5,
        }))
        .unwrap();
    editor
        .execute(Command::from(hex_project::RoutingCommand::SetReturnFeed {
            source: ret_a,
            destination: ret_b,
            gain: 0.5,
        }))
        .unwrap();

    // Put distinct CLAP effects on ret_a (with bounded 6-frame tail), ret_b, and Main.
    let cfg_ret_a = ClapEffectConfig {
        gain: 0.5,
        processor_latency: 2,
        bridge_latency: 4,
        tail_feedback: 0.5,
        tail_frames: 6,
    };
    let cfg_ret_b = ClapEffectConfig {
        gain: 0.5,
        processor_latency: 3,
        bridge_latency: 4,
        tail_feedback: 0.0,
        tail_frames: 0,
    };
    let cfg_main = ClapEffectConfig {
        gain: 0.5,
        processor_latency: 1,
        bridge_latency: 4,
        tail_feedback: 0.0,
        tail_frames: 0,
    };
    let Created::Device(dev_ret_a) = editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertReturnDevice {
                return_track: ret_a,
                before: None,
                state: encode_hxcl_state(cfg_ret_a),
            },
        ))
        .unwrap()
    else {
        panic!("dev_ret_a");
    };
    let Created::Device(dev_ret_b) = editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertReturnDevice {
                return_track: ret_b,
                before: None,
                state: encode_hxcl_state(cfg_ret_b),
            },
        ))
        .unwrap()
    else {
        panic!("dev_ret_b");
    };
    let Created::Device(dev_main) = editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertMainDevice {
                before: None,
                state: encode_hxcl_state(cfg_main),
            },
        ))
        .unwrap()
    else {
        panic!("dev_main");
    };

    let revision = prepare_clap_revision(editor.project(), &media, &def).unwrap();
    // Main latency = ret_a (6) + ret_b (7) + main (5) = 18 frames.
    let main_latency = revision.arrangement().main_latency_frames() as usize;
    assert_eq!(main_latency, 18);

    let mut pb = SessionPlayback::new(revision).unwrap();
    pb.apply(SessionPlaybackCommand::Play).unwrap();
    let mut host = ClapOracleHost::new();
    let mut out = vec![[0.0; 2]; 48];
    pb.render_with_foreign_processors(&mut out, None, None, None, &mut host)
        .unwrap();

    // 1. Verify exact topological execution order: ret_a -> ret_b -> Main.
    let first_ret_a = host
        .call_order
        .iter()
        .position(|&entry| {
            entry
                == (
                    ProcessorChainOwner::Return(ret_a.value()),
                    dev_ret_a.value(),
                )
        })
        .expect("ret_a called");
    let first_ret_b = host
        .call_order
        .iter()
        .position(|&entry| {
            entry
                == (
                    ProcessorChainOwner::Return(ret_b.value()),
                    dev_ret_b.value(),
                )
        })
        .expect("ret_b called");
    let first_main = host
        .call_order
        .iter()
        .position(|&entry| entry == (ProcessorChainOwner::Main, dev_main.value()))
        .expect("main called");
    assert!(
        first_ret_a < first_ret_b && first_ret_b < first_main,
        "expected topological order ret_a < ret_b < main, got {:?}",
        host.call_order
    );

    // 2. Verify independent analytical fan-in + ReturnFeed + bounded-tail oracle.
    let mut tail_tap = [0.0f32; 2];
    let mut remaining_tail = 0u64;
    for t in 0..30 {
        let dry_a = if t < 8 { burst_a[t] } else { [0.0, 0.0] };
        let dry_b = if t < 8 { burst_b[t] } else { [0.0, 0.0] };

        let send_a = [dry_a[0] * 0.5, dry_a[1] * 0.5];
        let scaled_a = [send_a[0] * cfg_ret_a.gain, send_a[1] * cfg_ret_a.gain];
        let has_in = scaled_a[0] != 0.0 || scaled_a[1] != 0.0;
        if has_in {
            remaining_tail = cfg_ret_a.tail_frames;
        }
        let ret_a_out = if has_in || remaining_tail > 0 {
            if !has_in {
                remaining_tail -= 1;
            }
            [
                scaled_a[0] + tail_tap[0] * cfg_ret_a.tail_feedback,
                scaled_a[1] + tail_tap[1] * cfg_ret_a.tail_feedback,
            ]
        } else {
            [0.0, 0.0]
        };
        tail_tap = ret_a_out;

        let ret_b_out = [
            ret_a_out[0] * 0.5 * cfg_ret_b.gain,
            ret_a_out[1] * 0.5 * cfg_ret_b.gain,
        ];
        let summed = [
            dry_a[0] + dry_b[0] + ret_a_out[0] + ret_b_out[0],
            dry_a[1] + dry_b[1] + ret_a_out[1] + ret_b_out[1],
        ];
        let expected = [summed[0] * cfg_main.gain, summed[1] * cfg_main.gain];
        let actual = out[t + main_latency];
        assert!(
            (actual[0] - expected[0]).abs() < 1e-6 && (actual[1] - expected[1]).abs() < 1e-6,
            "frame {t}: actual={actual:?} expected={expected:?}"
        );
    }

    // Tail is strictly non-zero during the 6-frame decay (t = 8..14) and strictly zero afterwards (t >= 14).
    assert!(out[8 + main_latency][0] > 0.0, "bounded tail must ring out");
    assert_eq!(
        out[14 + main_latency],
        [0.0, 0.0],
        "bounded tail must terminate cleanly after max_tail_frames"
    );
}

#[test]
fn clap_offline_block_partition_invariance_seek_and_loop_wrap() {
    let def = ClapOfflineDefinition::foreign(8);
    let cfg = ClapEffectConfig {
        gain: 0.5,
        processor_latency: 5,
        bridge_latency: 4,
        tail_feedback: 0.0,
        tail_frames: 0,
    };
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let mut media = BTreeMap::new();
    let samples = make_ramp(128, 1.0, -0.75);
    let (track, _) = import_audio_track(&mut editor, &mut media, "looped", samples.clone());
    editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: encode_hxcl_state(cfg),
        }))
        .unwrap();
    editor
        .execute(Command::from(hex_project::TrackCommand::SetLoopRegion {
            start: 16,
            end: 64,
            enabled: true,
        }))
        .unwrap();

    let revision = prepare_clap_revision(editor.project(), &media, &def).unwrap();
    let latency = revision.arrangement().main_latency_frames() as usize;
    assert_eq!(latency, 9);

    // 1. Block partition invariance across single 128-frame render vs 16/32/64-frame chunks
    //    (crossing the loop wrap at frame 64 -> 16 twice).
    let render_partitioned = |block_size: usize| -> Vec<Frame> {
        let mut pb = SessionPlayback::new(Arc::clone(&revision)).unwrap();
        pb.apply(SessionPlaybackCommand::Play).unwrap();
        let mut host = ClapOracleHost::new();
        let mut out = vec![[0.0; 2]; 128];
        for chunk in out.chunks_mut(block_size) {
            pb.render_with_foreign_processors(chunk, None, None, None, &mut host)
                .unwrap();
        }
        out
    };
    let whole = render_partitioned(128);
    for block_size in [16, 32, 64] {
        let partitioned = render_partitioned(block_size);
        for (i, (a, b)) in whole.iter().zip(&partitioned).enumerate() {
            assert_eq!(
                [a[0].to_bits(), a[1].to_bits()],
                [b[0].to_bits(), b[1].to_bits()],
                "block size {block_size} diverged at frame {i}"
            );
        }
    }

    // Verify loop wrap oracle: dry reference (rendered via bypass) * cfg.gain matches
    // bit-for-bit across EVERY frame including the loop-end de-click crossfade seam,
    // and interior frames outside the seam match the analytical timeline formula.
    let mut dry_editor = Editor::new(editor.project().clone(), 4).unwrap();
    let clap_dev_id = dry_editor.project().tracks()[0].devices()[0].id();
    dry_editor
        .execute(Command::from(hex_project::DeviceCommand::RemoveDevice(
            clap_dev_id,
        )))
        .unwrap();
    let dry_rev = Arc::new(
        PreparedRevision::prepare(
            dry_editor.project(),
            &media,
            Arc::new(SineTable::new()),
            None,
        )
        .unwrap(),
    );
    let mut dry_pb = SessionPlayback::new(Arc::clone(&dry_rev)).unwrap();
    dry_pb.apply(SessionPlaybackCommand::Play).unwrap();
    let mut dry_looped = vec![[0.0; 2]; 128];
    dry_pb.render(&mut dry_looped).unwrap();
    for i in 0..(128 - latency) {
        let expected = [dry_looped[i][0] * cfg.gain, dry_looped[i][1] * cfg.gain];
        assert_eq!(whole[i + latency], expected, "loop wrap frame {i}");
    }
    // Check explicit post-wrap analytical frame (timeline 64 -> wrapped to 16; +16 = frame 32).
    assert_eq!(
        whole[64 + 16 + latency],
        [samples[32][0] * cfg.gain, samples[32][1] * cfg.gain],
        "post-wrap analytical frame"
    );

    // 2. Seek invariance: seeking to frame 24 aligns to frame 24 cleanly across partitions.
    let render_from_seek = |block_size: usize| -> Vec<Frame> {
        let mut pb = SessionPlayback::new(Arc::clone(&revision)).unwrap();
        pb.apply(SessionPlaybackCommand::Seek(24)).unwrap();
        pb.apply(SessionPlaybackCommand::Play).unwrap();
        let mut host = ClapOracleHost::new();
        let mut out = vec![[0.0; 2]; 64];
        for chunk in out.chunks_mut(block_size) {
            pb.render_with_foreign_processors(chunk, None, None, None, &mut host)
                .unwrap();
        }
        out
    };
    let seek_whole = render_from_seek(64);
    assert_eq!(seek_whole, render_from_seek(16));
    let mut dry_seek_pb = SessionPlayback::new(dry_rev).unwrap();
    dry_seek_pb.apply(SessionPlaybackCommand::Seek(24)).unwrap();
    dry_seek_pb.apply(SessionPlaybackCommand::Play).unwrap();
    let mut dry_seek = vec![[0.0; 2]; 64];
    dry_seek_pb.render(&mut dry_seek).unwrap();
    for i in 0..(64 - latency) {
        let expected = [dry_seek[i][0] * cfg.gain, dry_seek[i][1] * cfg.gain];
        assert_eq!(seek_whole[i + latency], expected, "seek frame {i}");
    }
    assert_eq!(
        seek_whole[latency],
        [samples[24][0] * cfg.gain, samples[24][1] * cfg.gain],
        "seek anchor frame 24"
    );
}

#[test]
fn clap_offline_fails_closed_for_invalid_state_routes_missing_provider_and_late_error_rollback() {
    let def = ClapOfflineDefinition::foreign(8);
    let valid_cfg = ClapEffectConfig {
        gain: 0.5,
        processor_latency: 3,
        bridge_latency: 4,
        tail_feedback: 0.0,
        tail_frames: 0,
    };

    // 1. Invalid HXCL states refused consistently for both direct edits and snapshot-decoded projects.
    let invalid_states = [
        // Wrong magic bytes
        NativeDeviceState::new(CLAP_DEVICE_TYPE_ID, 1, vec![0x00; HXCL_HEADER_BYTES]).unwrap(),
        // Unsupported state version 2
        encode_raw_hxcl(
            2,
            HXCL_PLATFORM_MACOS_ARM64,
            HXCL_FLAG_STATE_PRESENT,
            CLAP_PLUGIN_ID,
            CLAP_PROFILE,
            &valid_cfg.encode_chunk(),
        ),
        // Unsupported platform byte
        encode_raw_hxcl(
            1,
            2,
            HXCL_FLAG_STATE_PRESENT,
            CLAP_PLUGIN_ID,
            CLAP_PROFILE,
            &valid_cfg.encode_chunk(),
        ),
        // Missing state flag
        encode_raw_hxcl(
            1,
            HXCL_PLATFORM_MACOS_ARM64,
            0,
            CLAP_PLUGIN_ID,
            CLAP_PROFILE,
            &[],
        ),
    ];
    for (idx, bad_state) in invalid_states.into_iter().enumerate() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        let mut media = BTreeMap::new();
        let (track, _) =
            import_audio_track(&mut editor, &mut media, "bad", make_ramp(16, 1.0, 1.0));
        editor
            .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track,
                before: None,
                state: bad_state,
            }))
            .unwrap();
        assert!(
            prepare_clap_revision(editor.project(), &media, &def).is_err(),
            "edited invalid HXCL case {idx} must fail closed"
        );
        let decoded = Project::from_snapshot(editor.project().snapshot()).unwrap();
        assert!(
            prepare_clap_revision(&decoded, &media, &def).is_err(),
            "decoded invalid HXCL case {idx} must fail closed"
        );
    }

    // 2. Missing foreign provider (built-in native registry only) refuses both edited & decoded projects.
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let mut media = BTreeMap::new();
    let (track, _) = import_audio_track(&mut editor, &mut media, "t1", make_ramp(64, 0.5, -0.5));
    let (key_track, _) =
        import_audio_track(&mut editor, &mut media, "key", make_ramp(64, 0.2, 0.2));
    let Created::Device(clap_dev) = editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: encode_hxcl_state(valid_cfg),
        }))
        .unwrap()
    else {
        panic!("clap_dev");
    };
    assert!(
        PreparedRevision::prepare(editor.project(), &media, Arc::new(SineTable::new()), None)
            .is_err(),
        "missing CLAP provider must refuse compilation"
    );
    let decoded = Project::from_snapshot(editor.project().snapshot()).unwrap();
    assert!(
        PreparedRevision::prepare(&decoded, &media, Arc::new(SineTable::new()), None).is_err(),
        "missing CLAP provider must refuse decoded project"
    );

    // 3. Unsupported route: CLAP effect rejects sidechain routing consistently.
    assert!(
        editor
            .execute(Command::from(hex_project::RoutingCommand::SetSidechain {
                device: clap_dev,
                source: Some(key_track),
            }))
            .is_err(),
        "CLAP stereo effect must refuse unsupported sidechain routing"
    );

    // 4. Admitted CLAP effect rendered without a foreign processor endpoint fails closed.
    let revision = prepare_clap_revision(editor.project(), &media, &def).unwrap();
    let mut pb_no_host = SessionPlayback::new(Arc::clone(&revision)).unwrap();
    pb_no_host.apply(SessionPlaybackCommand::Play).unwrap();
    let mut silent_buf = [[0.25; 2]; 16];
    assert!(
        pb_no_host.render(&mut silent_buf).is_err(),
        "rendering an admitted CLAP effect without foreign processors must fail closed"
    );

    // 5. Mid-block foreign processor crash fails closed with late-error rollback & rejection.
    let mut pb_crash = SessionPlayback::new(Arc::clone(&revision)).unwrap();
    pb_crash.apply(SessionPlaybackCommand::Play).unwrap();
    let mut host = ClapOracleHost::new();
    let mut first = [[0.0; 2]; 16];
    pb_crash
        .render_with_foreign_processors(&mut first, None, None, None, &mut host)
        .unwrap();
    let position_before_crash = pb_crash.arrangement_frame();
    host.reset();
    host.fail_on_call = Some(1);
    let mut second = [[0.9; 2]; 16];
    assert!(
        pb_crash
            .render_with_foreign_processors(&mut second, None, None, None, &mut host)
            .is_err(),
        "crashing CLAP processor must fail closed"
    );
    assert!(
        host.revoked && host.rejections >= 1,
        "callback must invoke reject_callback"
    );
    assert!(
        second.iter().all(|&f| f == [0.0, 0.0]),
        "failed render must zero output buffer"
    );
    assert_eq!(
        pb_crash.arrangement_frame(),
        position_before_crash,
        "late-error rollback must preserve transport position"
    );

    // 6. Unavailable & PoweredOff CLAP observation/projection parity.
    let unavail_def = ClapOfflineDefinition {
        mode: ClapRuntimeMode::Unavailable,
    };
    let unavail_rev = prepare_clap_revision(editor.project(), &media, &unavail_def).unwrap();
    let observed = PreparedPlaybackObservation::prepare_on_control(&unavail_rev).unwrap();
    assert!(
        observed
            .device_render_work_meters()
            .any(|dev| dev.device_id == clap_dev.value()
                && dev.processing == PreparedDeviceProcessing::Unavailable),
        "unavailable CLAP effect must be reported as Unavailable, not Native"
    );

    let mut main_editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Device(main_clap) = main_editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertMainDevice {
                before: None,
                state: encode_hxcl_state(valid_cfg),
            },
        ))
        .unwrap()
    else {
        panic!("main_clap");
    };
    main_editor
        .execute(Command::from(hex_project::DeviceCommand::SetDeviceBypass {
            device: main_clap,
            bypassed: true,
        }))
        .unwrap();
    let off_def = ClapOfflineDefinition {
        mode: ClapRuntimeMode::PoweredOff,
    };
    let off_rev = prepare_clap_revision(main_editor.project(), &BTreeMap::new(), &off_def).unwrap();
    assert_eq!(
        off_rev.sole_powered_off_main_device_on_control(),
        Some(main_clap.value())
    );
}
